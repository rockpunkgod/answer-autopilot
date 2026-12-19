//! A /healthz success does not prove that the upstream returns relevant originals.
//! Restore the known-good photo probe, independently of the normal image journal.
use super::{journal, matching, provider, wall_now};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Mutex, thread, time::Duration};

const CHECK_SECONDS: f64 = 600.;
const CHECK_FILE: &str = "zyb-search-check.json";
static PROBE_LOCK: Mutex<()> = Mutex::new(());
static STATE_LOCK: Mutex<()> = Mutex::new(());

fn load(home: &Path) -> Value {
    fs::read(home.join(CHECK_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn save(home: &Path, state: &Value) -> Result<(), String> {
    journal::save(&home.join(CHECK_FILE), state)
}

fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name].as_str().unwrap_or("")
}

fn append_history(state: &mut Value, event: Value) {
    let mut entries = state["history"].as_array().cloned().unwrap_or_default();
    entries.drain(..entries.len().saturating_sub(19));
    entries.push(event);
    state["history"] = entries.into();
}

fn photo_id(digest: &str) -> &str {
    digest.get(..12).unwrap_or(digest)
}

fn eligible(db: &Connection, v: &Value, config: &provider::ZybConfig) -> bool {
    let digest = text(v, "sha256");
    // Older journals also contain writing prompts. A matching hash alone
    // cannot authorize uploading one again for a health probe.
    v["objective_original"] == true
        && !text(v, "text").is_empty()
        && !digest.is_empty()
        && v["question"].as_i64().is_some_and(|id| {
            crate::worker::writing::images::probe_allowed(db, id, digest)
        })
        && config
            .authorized_image_sha256
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|x| x == digest))
        && fs::metadata(text(v, "path"))
            .is_ok_and(|m| m.is_file() && (1..=12 * 1024 * 1024).contains(&m.len()))
        && fs::read(text(v, "path")).is_ok_and(|b| journal::sha(b) == digest)
}

fn known_good_from_history(
    db: &Connection,
    config: &provider::ZybConfig,
    exclude: &str,
) -> Result<Option<Value>, String> {
    // Only matches made using the original image OCR, not second reads, the erased
    // derivative or the paper bank. Use the already-open database, issuing SELECTs.
    let rows = crate::store::rows(
        db,
        "SELECT id,search_result FROM questions WHERE search_result LIKE '%\"MATCHED\"%' ORDER BY id DESC LIMIT 50",
        [],
    )
    .map_err(|e| e.to_string())?;
    for row in rows {
        let Ok(result) = serde_json::from_str::<Value>(text(&row, "search_result")) else {
            continue;
        };
        for r in result["images"].as_array().into_iter().flatten() {
            let digest = text(r, "image_sha256");
            if r["objective_original"] != true
                || r["status"] != "MATCHED"
                || crate::config::truthy(&r["matched_on"])
                || digest.is_empty()
                || digest == exclude
                || config
                    .authorized_image_sha256
                    .as_ref()
                    .is_some_and(|a| !a.iter().any(|h| h == digest))
            {
                continue;
            }
            let candidate = r["candidates"].as_array().into_iter().flatten().find(|v| {
                v["hint_id"] == r["matches"][0]["candidate_id"] && v["hint_id"].is_string()
            });
            let Some(candidate) = candidate else { continue };
            let images = crate::store::rows(
                db,
                "SELECT image_path FROM messages WHERE question_id=? AND image_path IS NOT NULL ORDER BY id DESC",
                [row["id"].as_i64().unwrap_or_default()],
            )
            .map_err(|e| e.to_string())?;
            for image in images {
                let reference = json!({
                    "path":image["image_path"],"sha256":digest,"text":candidate["text"],
                    "question":row["id"],"image":r["image"],"found_at":null,"objective_original":true
                });
                if eligible(db, &reference, config) {
                    return Ok(Some(reference));
                }
            }
        }
    }
    Ok(None)
}

pub(super) struct Recheck<'a> {
    pub home: &'a Path,
    pub db: &'a Connection,
    pub config: &'a provider::ZybConfig,
}

impl Recheck<'_> {
    /// The service refused a live search outright. The saved state says so instead of
    /// repeating an older verdict on its results.
    pub fn refused(&self, reason: &str) {
        let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(self.home);
        let now = wall_now();
        state["verdict"] = "unknown".into();
        state["reason"] = reason.into();
        state["checked_at"] = now.into();
        if !crate::config::truthy(&state["since"]) {
            state["since"] = now.into();
        }
        append_history(&mut state, json!({"at":now,"verdict":"unknown","longest":0,"reason":reason}));
        let _ = save(self.home, &state);
    }

    pub fn remember(&self, mut reference: Value, live_run: Option<usize>) {
        let _ = self.remember_at(&mut reference, live_run, wall_now());
    }

    fn remember_at(
        &self,
        reference: &mut Value,
        live_run: Option<usize>,
        now: f64,
    ) -> Result<(), String> {
        let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(self.home);
        let digest = text(reference, "sha256");
        if let Some(longest) = live_run
            && matches!(text(&state, "verdict"), "degraded" | "unknown")
            && state["reference"]["sha256"] == digest
        {
            state["verdict"] = "ok".into();
            state["reason"] = Value::Null;
            state["since"] = Value::Null;
            state["checked_at"] = now.into();
            state["longest"] = longest.into();
            append_history(
                &mut state,
                json!({"at":now,"verdict":"ok","photo":photo_id(digest),"longest":longest,"source":"live_original"}),
            );
        }
        reference["found_at"] = now.into();
        state["reference"] = reference.clone();
        save(self.home, &state)
    }

    pub fn check(&self, has_writing: bool) -> Value {
        if has_writing {
            return json!({"verdict":"unknown","reason":"混合卷面保留本地核验，不另取旧图复查"});
        }
        self.check_with(
            &provider::post_search,
            wall_now,
            || thread::sleep(Duration::from_secs(2)),
            provider::waiting,
        )
    }

    fn check_with(
        &self,
        send: &provider::Sender<'_>,
        now: impl Fn() -> f64,
        pause: impl Fn(),
        waiting: impl Fn() -> bool,
    ) -> Value {
        self.try_check(send, now, pause, waiting)
            .unwrap_or_else(|reason| json!({"verdict":"unknown","reason":reason}))
    }

    fn try_check(
        &self,
        send: &provider::Sender<'_>,
        now: impl Fn() -> f64,
        pause: impl Fn(),
        waiting: impl Fn() -> bool,
    ) -> Result<Value, String> {
        let _probe = PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let initial = load(self.home);
        if matches!(text(&initial, "verdict"), "ok" | "degraded" | "unknown")
            && now() - initial["checked_at"].as_f64().unwrap_or(0.) < CHECK_SECONDS
        {
            return Ok(
                json!({"verdict":initial["verdict"],"checked_at":initial["checked_at"],"reason":initial["reason"],"since":initial["since"],"reused":true}),
            );
        }
        let mut reference = initial["reference"].clone();
        if !eligible(self.db, &reference, self.config) {
            let Some(found) = known_good_from_history(self.db, self.config, "")? else {
                return Ok(
                    json!({"verdict":"unknown","reason":"没有之前确认过原题的照片可供复查"}),
                );
            };
            reference = found;
        }
        let started = now();
        let mut checked = Vec::new();
        let mut reason = None;
        let mut longest = 0;
        let mut matched = false;
        for attempt in 0..2 {
            if attempt != 0 {
                if let Ok(Some(alternate)) =
                    known_good_from_history(self.db, self.config, text(&reference, "sha256"))
                {
                    reference = alternate;
                }
                pause();
            }
            // Same loopback provider and rate limit as normal searches; only the
            // per-image local journal is bypassed to obtain a fresh verdict.
            let digest = photo_id(text(&reference, "sha256"));
            let result = if waiting() {
                Err("ZYB_RATE_LIMIT_WAIT".to_owned())
            } else {
                if !eligible(self.db, &reference, self.config) {
                    return Ok(json!({"verdict":"unknown","reason":"复查前原图或可用范围变更"}));
                }
                let snapshot = json!({"attachments":[{"path":reference["path"],"sha256":reference["sha256"]}]});
                provider::search_originals(
                    &snapshot,
                    self.config,
                    &self.home.join("zyb-search"),
                    Some(send),
                    false,
                    false,
                )
            };
            let detail = match result {
                Ok(value)
                    if value["images"][0]["status"].is_string()
                        && value["images"][0]["status"] != "UNAVAILABLE" =>
                {
                    value["images"][0].clone()
                }
                Ok(value) => {
                    reason = Some(
                        value["images"][0]["error"]
                            .as_str()
                            .unwrap_or("ZYB_CHECK_UNAVAILABLE")
                            .to_owned(),
                    );
                    checked.push(json!({"photo":digest,"error":reason}));
                    break;
                }
                Err(error) => {
                    reason = Some(error);
                    checked.push(json!({"photo":digest,"error":reason}));
                    break;
                }
            };
            let (matches, run) = matching::confirm(
                text(&reference, "text"),
                detail["question_candidates"]
                    .as_array()
                    .map_or(&[], Vec::as_slice),
            );
            longest = run;
            matched = !matches.is_empty();
            checked.push(json!({"photo":digest,"longest":longest,"matched":matched}));
            if matched {
                break;
            }
        }
        let verdict = if reason.is_some() {
            "unknown"
        } else if matched {
            "ok"
        } else {
            "degraded"
        };
        let finished = now();
        let _state = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(self.home);
        if state["verdict"] == "ok" && state["checked_at"].as_f64().unwrap_or(0.) > started {
            return Ok(json!({"verdict":"ok","checked_at":state["checked_at"],"reused":true}));
        }
        if (matched || state["reference"].is_null())
            && state["reference"]["found_at"].as_f64().unwrap_or(0.) <= started
        {
            state["reference"] = reference.clone();
        }
        let since = if verdict == "ok" {
            Value::Null
        } else if crate::config::truthy(&state["since"]) {
            state["since"].clone()
        } else if verdict == "degraded" {
            finished.into()
        } else {
            Value::Null
        };
        state["verdict"] = verdict.into();
        state["checked_at"] = finished.into();
        state["longest"] = longest.into();
        state["reason"] = json!(reason);
        state["since"] = since.clone();
        append_history(
            &mut state,
            json!({"at":finished,"verdict":verdict,"longest":longest,"probes":checked}),
        );
        save(self.home, &state)?;
        Ok(
            json!({"verdict":verdict,"reason":reason,"checked_at":finished,"longest":longest,"since":since,"reference":photo_id(text(&reference,"sha256")),"probes":checked,"reused":false}),
        )
    }
}

/// Noise that was confirmed untrustworthy must not be replayed as a finished
/// response next time. Preserve the existing journal receipt handling/cooldown.
pub(super) fn forget(home: &Path, detail: &Value, original_hash: &str) {
    let digest = detail["uploaded_copy"]["sha256"]
        .as_str()
        .unwrap_or(original_hash);
    let _ = journal::forget(&home.join("zyb-search"), digest);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn printed() -> String {
        "A river runs through a valley with unusual plants and tiny insects. Every morning the research team counts the butterflies near the trees before recording the temperature and observing the birds. This experiment studies the relation between changing seasons and local wildlife.".into()
    }

    fn image(home: &Path, name: &str, pixel: u8) -> Value {
        let path = home.join(name);
        image::RgbImage::from_pixel(32, 32, image::Rgb([pixel, 31, 99]))
            .save(&path)
            .unwrap();
        json!({"path":path,"sha256":journal::sha(fs::read(&path).unwrap()),
               "text":printed(),"question":1,"image":1,"found_at":null,"objective_original":true})
    }

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE kv(key TEXT PRIMARY KEY, value TEXT);
                          CREATE TABLE questions(id INTEGER, search_result TEXT);
                          CREATE TABLE messages(id INTEGER, question_id INTEGER, image_path TEXT);",
        )
        .unwrap();
        db
    }

    fn add_known(db: &Connection, p: &Value, id: i64, matched_on: Option<&str>) {
        db.execute(
            "INSERT INTO questions VALUES (?,?)",
            rusqlite::params![
                id,
                json!({"images":[{
                   "status":"MATCHED","image":1,"image_sha256":p["sha256"],
                   "objective_original":p["objective_original"],
                   "matched_on":matched_on,
                   "matches":[{"candidate_id":"example"}],
                   "candidates":[{"hint_id":"example","text":p["text"]}]
                }]})
                .to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages VALUES (?,?,?)",
            rusqlite::params![id, id, text(p, "path")],
        )
        .unwrap();
    }

    fn config() -> provider::ZybConfig {
        provider::ZybConfig {
            enabled: true,
            allow_image_upload: true,
            max_images: 1,
            ..Default::default()
        }
    }

    fn response(bytes: &[u8], content: &str) -> Value {
        json!({"metadata":{"imageSha256":journal::sha(bytes),"protocolVersion":journal::PROTOCOL},
               "summary":{"matchCount":1},
               "decoded":{"mainPageInfo":[{"tidInfo":{"question":{"content":content}}}]}})
    }

    #[test]
    fn fs_ticket_096_recheck_after_a_pause_cannot_reuse_a_restricted_photo() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let db = db();
        let cfg = config();
        let old = image(home, "probe.png", 87);
        add_known(&db, &old, 1, None);
        save(home, &json!({"reference":old})).unwrap();
        let check = Recheck {
            home,
            db: &db,
            config: &cfg,
        };
        let calls = Cell::new(0);
        let result = check.check_with(
            &|_, bytes| {
                calls.set(calls.get() + 1);
                Ok(response(bytes, "A completely different passage."))
            },
            || 1600.,
            || {
                db.execute(
                    "INSERT INTO kv(key,value) VALUES (?,'1')",
                    [format!("writing_snapshot:1:{}", text(&old, "sha256"))],
                )
                .unwrap();
            },
            || false,
        );
        assert_eq!(result["verdict"], "unknown");
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn fs_ticket_094_probe_rechecks_the_original_even_after_a_successful_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let db = db();
        let cfg = config();
        let old = image(home, "origin.png", 32);
        add_known(&db, &old, 1, None);
        save(home, &json!({"reference":old})).unwrap();
        let check = Recheck {
            home,
            db: &db,
            config: &cfg,
        };
        assert!(eligible(&db, &old, &cfg));
        assert_eq!(check.check(true)["verdict"], "unknown");
        let key = format!("writing_snapshot:1:{}", text(&old, "sha256"));
        db.execute("INSERT INTO kv(key,value) VALUES (?,'true')", [key])
            .unwrap();
        assert!(!eligible(&db, &old, &cfg));
        assert!(known_good_from_history(&db, &cfg, "").unwrap().is_none());
        let result = check.check_with(
            &|_, _| panic!("private page sent"),
            || 1600.,
            || panic!(),
            || false,
        );
        assert_eq!(result["verdict"], "unknown");
    }

    #[test]
    fn fs_ticket_082_unscoped_historical_original_is_not_a_probe() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let db = db();
        let cfg = config();
        let mut old = image(home, "old.png", 71);
        old.as_object_mut().unwrap().shift_remove("objective_original");
        add_known(&db, &old, 1, None);
        save(home, &json!({"reference":old})).unwrap();
        let check = Recheck { home, db: &db, config: &cfg };
        let result = check.check_with(
            &|_, _| panic!("unscoped historical page was uploaded"),
            || 1_600.,
            || panic!(),
            || false,
        );
        assert_eq!(result["verdict"], "unknown");
        let safe = image(home, "objective.png", 53);
        add_known(&db, &safe, 2, None);
        let chosen = known_good_from_history(&db, &cfg, "").unwrap().unwrap();
        assert_eq!(chosen["sha256"], safe["sha256"]);
    }

    #[test]
    fn aa_037_probe_bounds_cooldown_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let d = db();
        let p1 = image(home, "one.png", 20);
        let p2 = image(home, "two.png", 40);
        let derivative = image(home, "derivative.png", 80);
        add_known(&d, &p1, 1, None);
        add_known(&d, &p2, 2, None);
        add_known(&d, &derivative, 3, Some("second_read"));
        let cfg = config();
        let check = Recheck {
            home,
            db: &d,
            config: &cfg,
        };
        let prior = json!({"verdict":"degraded","checked_at":1000.,"since":900.,
                           "history":vec![json!({"verdict":"degraded"});20]});
        save(home, &prior).unwrap();

        // A previously cached response must not be taken as a current health probe.
        let bytes = fs::read(text(&p2, "path")).unwrap();
        let upload = answer_vision::upload::fit_for_upload(&bytes, 1600, 1_000_000).unwrap();
        journal::call_once(&home.join("zyb-search"), &upload, false, |b| {
            Ok(response(b, &printed()))
        })
        .unwrap();
        let calls = Cell::new(0);
        let unrelated = |_: &provider::ZybConfig, b: &[u8]| {
            calls.set(calls.get() + 1);
            Ok(response(b, "The triangle contains a number of corners."))
        };
        let pauses = Cell::new(0);
        let result = check.check_with(
            &unrelated,
            || 1600.,
            || pauses.set(pauses.get() + 1),
            || false,
        );
        assert_eq!(result["verdict"], "degraded");
        assert_eq!(calls.get(), 2);
        assert_eq!(pauses.get(), 1);
        assert_eq!(result["probes"][0]["photo"], photo_id(text(&p2, "sha256")));
        assert_eq!(result["probes"][1]["photo"], photo_id(text(&p1, "sha256")));
        let state = load(home);
        assert_eq!(state["history"].as_array().unwrap().len(), 20);
        assert_eq!(state["since"], 900.);
        assert_eq!(state["checked_at"], 1600.);
        assert_eq!(
            check.check_with(
                &unrelated,
                || 2199.,
                || panic!("no second request"),
                || false
            )["reused"],
            true
        );
        assert_eq!(calls.get(), 2);

        let waiting = check.check_with(&unrelated, || 2200., || panic!("no retry"), || true);
        assert_eq!(waiting["verdict"], "unknown");
        assert_eq!(waiting["reason"], "ZYB_RATE_LIMIT_WAIT");
        assert_eq!(load(home)["since"], 900.);
        assert_eq!(calls.get(), 2);
        let rate_limited = |_: &provider::ZybConfig, _: &[u8]| {
            calls.set(calls.get() + 1);
            Err("ZYB_UPSTREAM_HTTP_429".into())
        };
        let failed = check.check_with(
            &rate_limited,
            || 2800.,
            || panic!("no retry after 429"),
            || false,
        );
        assert_eq!(failed["reason"], "ZYB_UPSTREAM_HTTP_429");
        assert_eq!(failed["verdict"], "unknown");
        assert_eq!(calls.get(), 3);
        assert_eq!(load(home)["since"], 900.);
        let good = |_: &provider::ZybConfig, b: &[u8]| {
            calls.set(calls.get() + 1);
            Ok(response(b, &printed()))
        };
        assert_eq!(
            check.check_with(&good, || 3400., || panic!("no retry after match"), || false)["verdict"],
            "ok"
        );
        assert_eq!(calls.get(), 4);
        let state = load(home);
        assert!(state["since"].is_null());
        assert!(state["reason"].is_null());
        assert_eq!(
            state["history"].as_array().unwrap().last().unwrap()["verdict"],
            "ok"
        );
        assert_eq!(
            check.check_with(&unrelated, || 3401., || panic!("no retry"), || false)["reused"],
            true
        );
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn aa_037_probe_recovery_requires_fresh_known_original_and_scope() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let d = db();
        let mut p = image(home, "one.png", 10);
        add_known(&d, &p, 1, None);
        let mut cfg = config();
        cfg.authorized_image_sha256 = Some(vec!["0".repeat(64)]);
        let check = Recheck {
            home,
            db: &d,
            config: &cfg,
        };
        save(
            home,
            &json!({"verdict":"degraded","checked_at":1000.,"since":900.,"reference":p}),
        )
        .unwrap();
        let missing = check.check_with(
            &|_, _| panic!("unauthorized probe"),
            || 1600.,
            || panic!(),
            || false,
        );
        assert_eq!(missing["verdict"], "unknown");
        assert_eq!(load(home)["since"], 900.);
        cfg.authorized_image_sha256 = None;
        let check = Recheck {
            home,
            db: &d,
            config: &cfg,
        };
        check.remember_at(&mut p, None, 1600.).unwrap();
        assert_eq!(load(home)["verdict"], "degraded");
        check.remember_at(&mut p, Some(200), 1601.).unwrap();
        let state = load(home);
        assert_eq!(state["verdict"], "ok");
        assert!(state["since"].is_null());
        assert_eq!(state["history"][0]["source"], "live_original");
        assert_eq!(state["checked_at"], 1601.);
    }

    #[test]
    fn aa_037_forget_degraded_response_allows_next_normal_request() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let cache = home.join("zyb-search");
        let bytes = b"synthetic upload";
        let digest = journal::sha(bytes);
        journal::call_once(&cache, bytes, false, |b| {
            Ok(response(b, "irrelevant result"))
        })
        .unwrap();
        forget(
            home,
            &json!({"uploaded_copy":{"sha256":digest}}),
            "unused original hash",
        );
        assert!(journal::call_once(&cache, bytes, true, |_| panic!("cache-only")).is_err());
        let (_, proof) =
            journal::call_once(&cache, bytes, false, |b| Ok(response(b, &printed()))).unwrap();
        assert_eq!(proof["reused"], false);
    }

    /// 2026-12-19: the service began to answer "sign in first" in place of a question, sometimes
    /// beside made-up ones. It was reported as untrustworthy results, the notice was kept as a
    /// candidate question, and every photo was still uploaded, with two probes after it.
    #[test]
    fn fs_infra_087_a_login_notice_is_a_refusal_and_not_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let db = db();
        let cfg = config();
        let photo = image(home, "asked.png", 10);
        let snap = json!({"attachments":[{"path":photo["path"],"sha256":photo["sha256"]}]});
        // As it really arrives (ticket 899): the words alone, without the tags, were not enough.
        let notice = "【<strong><font color='red'>登录提醒</font></strong>】<br/>亲爱的用户，请【<strong><font color='red'>先在个人中心登录</font></strong>】后再使用相关功能，以获得最佳的使用体验。<br/><font color='red'>※</font>以上为提示信息，非正式题目。";
        let cache = home.join("zyb-search");
        // An answer saved before the notice was recognised.
        let bytes = fs::read(text(&photo, "path")).unwrap();
        journal::call_once(&cache, &bytes, false, |b| Ok(response(b, notice))).unwrap();
        let read = |cached_only| provider::search_originals(&snap, &cfg, &cache, None, cached_only, false).unwrap()["images"][0].clone();
        let old = read(true);
        assert_eq!((&old["status"], &old["error"]), (&json!("UNAVAILABLE"), &json!(provider::LOGIN_REQUIRED)));
        assert!(old["question_candidates"].is_null());
        // It is not replayed once the service answers again.
        assert_eq!(read(true)["error"], "ZYB_RESULT_NOT_CACHED");

        let check = Recheck { home, db: &db, config: &cfg };
        save(home, &json!({"verdict":"degraded","checked_at":1000.,"since":900.,"reference":photo})).unwrap();
        check.refused(provider::LOGIN_REQUIRED);
        let state = load(home);
        assert_eq!((&state["verdict"], &state["since"], &state["reference"]), (&json!("unknown"), &json!(900.), &photo));
        let shown = crate::service::health::search_status(&json!({"status":"ok","protocolVersion":"14.53.0"}), &state);
        assert!(shown["ok"] == false && shown["online"] == true && text(&shown, "message").contains("要求登录"), "{shown}");
        // An ordinary page is still read.
        let send = |_: &provider::ZybConfig, b: &[u8]| Ok(response(b, &printed()));
        let page = provider::search_originals(&snap, &cfg, &cache, Some(&send), false, false).unwrap();
        assert!(page["images"][0]["error"].is_null() && !page["images"][0]["question_candidates"].as_array().unwrap().is_empty());
    }
}
