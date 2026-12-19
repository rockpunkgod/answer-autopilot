use super::sequence::{self, Batch};
use super::*;
use crate::cursor::{cases::CaseRecorder, locator, record_cards, state};
use image::RgbImage;
use rusqlite::OptionalExtension;
pub(super) const GAP: &str = "补读未读数时两屏之间未能连上，保留读位并缩小步幅重试";
pub(super) const UNCONFIRMED: &str = "最新位置未确认，保留已读位置";
pub(super) const RELOCATING: &str = "正在重新定位已读消息";
const SHORT_PHOTOS: &str = "图片批次未覆盖未读数，保留原读位重读";

pub(super) fn search_key(group: &str) -> String {
    format!("anchor_retries:{group}")
}

pub(super) fn missed_searches(db: &Connection, group: &str, last_id: i64) -> Result<u64> {
    Ok(ledger::kv(db, &search_key(group))?
        .filter(|v| v["last_id"].as_i64() == Some(last_id))
        .and_then(|v| v["misses"].as_u64())
        .unwrap_or_default()
        .min(2))
}
pub(super) fn unconfirmed_budget(st: &Settings) -> f64 {
    let ack = st.values["ack_deadline_minutes"].as_f64().unwrap_or(15.);
    let settle = st.values["settle_seconds"].as_f64().unwrap_or(120.);
    (ack * 60. - settle - 120.).max(60.)
}
/// Retries come at most 300 seconds apart. A count whose last unconfirmed read is older than
/// this starts again: reading had stopped (off duty, paused, group off, service stopped) or
/// kept failing in other ways.
const LAPSED: f64 = 900.;
/// Where the reads that found the screen unconfirmed are counted: `since` (when the first was),
/// `last`, `reads`, and `searched` once the one search of older screens has found nothing. A
/// completed read clears it (`record_read`); other failures leave it as it is.
pub(crate) fn unconfirmed_key(g: &str) -> String {
    format!("unconfirmed_reads:{g}")
}
/// Counts one more unconfirmed read and keeps the read position for a retry.
fn unconfirmed<T>(
    db: &Connection,
    g: &str,
    waiting: &Value,
    now: f64,
    searched: bool,
) -> Result<T> {
    retry_unconfirmed(db, g, waiting, now, searched, None)
}

const MIXED: &str = "最新位置未确认，助教回复之前可能有未答学生，保留未读继续重试";

fn wait_mixed<T>(
    db: &Connection,
    r: &Request<'_>,
    last: i64,
    waiting: &Value,
    warned: bool,
    prefix: &Value,
) -> Result<T> {
    let overdue = waiting["reads"].as_u64().unwrap_or(0) >= 3
        && waiting["since"].as_f64()
            .is_some_and(|t| r.epoch >= t + unconfirmed_budget(r.st));
    if overdue && !warned {
        notice(db, r.group, None, r.at, "WARN", MIXED)?;
    }
    let mixed = json!({"last_id":last, "expected":r.expected, "warned":warned || overdue, "prefix":prefix});
    retry_unconfirmed(db, r.group, waiting, r.epoch, true, Some(mixed))
}

fn retry_unconfirmed<T>(
    db: &Connection,
    g: &str,
    waiting: &Value,
    now: f64,
    searched: bool,
    mixed: Option<Value>,
) -> Result<T> {
    let mut next = json!({
        "since": waiting["since"].as_f64().unwrap_or(now),
        "last": now,
        "reads": waiting["reads"].as_u64().unwrap_or(0) + 1,
        "searched": searched,
    });
    let mut reason = UNCONFIRMED;
    if let Some(batch) = mixed {
        if batch["warned"] == true {
            // Leave the expired fast retry schedule and use regular viewport backoff.
            reason = MIXED;
        }
        next["mixed"] = batch;
    } else if let Some(photos) = waiting.get("short_photos") {
        // An intervening unconfirmed frame neither spends nor resets a photo retry.
        next["short_photos"] = photos.clone();
    }
    put(db, &unconfirmed_key(g), &next)?;
    Err(Error::Viewport(reason.into()))
}
pub struct Older {
    pub rows: Vec<Bubble>,
    pub shift: Option<i32>,
    /// This screen continues the one below it, and the two have no whole message in common
    /// (`screens::Shown::continues`). Its rows then all go before those already read.
    pub apart: bool,
    pub at: String,
}
impl Older {
    fn onto(&self, prior: &[Bubble], all: &[Bubble]) -> Option<Vec<Bubble>> {
        if self.apart {
            return Some([self.rows.as_slice(), all].concat());
        }
        sequence::fresh_join(self.rows.clone(), prior, all, self.shift)
    }
}
pub trait History {
    fn reactions(&self) -> Option<[crate::cursor::controls::Rect; 2]> {
        None
    }
    fn next(&mut self) -> Result<Option<Older>>;
    fn restore(&mut self) -> Result<()>;
    fn clip(&mut self) -> Result<Option<RgbImage>>;
    fn cases(&mut self) -> Option<&mut CaseRecorder>;
}
pub struct Request<'a> {
    pub st: &'a Settings,
    pub group: &'a str,
    pub latest: &'a [Bubble],
    pub at: &'a str,
    pub epoch: f64,
    pub expected: usize,
    pub signature: &'a str,
    pub bottom: BottomEvidence,
    pub saved: &'a Value,
    pub previous: u8,
    pub group_state: &'a Value,
}
// After an initial gap, start small. Repeated retries at the same notch
// can cut the same bubble indefinitely. Change only the sampling positions.
pub(super) fn unread_step(db: &Connection, group: &str, previous: &Value) -> Result<i32> {
    if previous != GAP && previous != SHORT_PHOTOS {
        return Ok(5);
    }
    let count = ledger::kv(db, &format!("viewport_retries:{group}"))?
        .and_then(|v| v.as_u64())
        .unwrap_or_default();
    Ok(if count >= 2 && count.is_multiple_of(2) { 2 } else { 1 })
}

fn fresh(
    db: &mut Connection,
    r: &Request<'_>,
    h: &mut impl History,
    burst: bool,
    prefix: &[Value],
    pool: Option<Vec<Bubble>>,
) -> Result<Vec<Bubble>> {
    let g = r.group;
    let last = db
        .query_row("SELECT last_ok_at FROM groups WHERE name=?", [g], |row| {
            row.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten()
        .and_then(|t| ledger::event_timestamp(&t));
    let latest = r.latest;
    let mut batch = Batch {
        db,
        st: r.st,
        group: g,
        latest,
        at: r.at,
        epoch: r.epoch,
        expected: r.expected,
        burst,
        last_read: None,
    };
    if burst
        && r.expected == 0
        && !latest.is_empty()
        && !latest
            .iter()
            .any(|m| m.side == "right" || m.side == "left" && roles::is_staff(r.st, m.name()))
    {
        batch.last_read = last
    }
    let check = latest
        .first()
        .is_some_and(|m| batch.student(m) && m.kind == "image")
        && (r.expected == 0 || r.expected >= sequence::counted(latest));
    let clip = if check { h.clip()? } else { None };
    let extend = pool.is_none();
    let mut all = pool.unwrap_or_else(|| latest.to_vec());
    let mut recovered = None;
    if let Some(clip) = &clip
        && let Some(i) = batch.edge(clip, &all)
        && batch.same_student(&all[i])?
    {
        recovered = Some(all[i].id())
    }
    let mut seek = clip.is_some() && recovered.is_none();
    let mut satisfied = batch.enough(&all, &all);
    let mut count = sequence::mixed_count(&all, prefix, r.expected);
    if extend && (seek || !satisfied || count.is_none() || batch.start(&all)?.1) {
        let mut prior = latest.to_vec();
        let limit = if r.expected > 0 {
            (r.st.values["history_recovery_pages"]
                .as_u64()
                .unwrap_or(120) as usize)
                .min(10.max(r.expected * 2))
        } else {
            6
        };
        for i in 1..=limit {
            let Some(older) = h.next()? else { break };
            activity(
                db,
                g,
                None,
                &format!("{g}：补读这一批新消息的开头，第 {i}/{limit} 屏"),
            )?;
            let mut matched = None;
            if seek && let Some(j) = clip.as_ref().and_then(|clip| batch.edge(clip, &older.rows)) {
                seek = false;
                if batch.same_student(&older.rows[j])? {
                    recovered = Some(older.rows[j].id());
                    matched = Some(j)
                }
            }
            // During resynchronization an old photo cannot make up the
            // unread count if the two pages may have skipped a message.
            // A verified clipped edge below is independent evidence.
            let need_overlap = (r.expected > sequence::counted(&all) || count.is_none())
                && older.rows.iter().chain(&all).any(incoming_photo);
            let connected = older
                .onto(&prior, &all)
                .filter(|rows| {
                    !need_overlap || older.apart || rows.len() < older.rows.len() + all.len()
                })
                .or_else(|| {
                    matched.filter(|_| all.len() == latest.len()).map(|j| {
                        let mut out = older.rows[..=j].to_vec();
                        out.extend_from_slice(&all);
                        out
                    })
                });
            let Some(joined) = connected else {
                let counted = sequence::counted(&all);
                if r.expected > counted || count.is_none() {
                    if cases::claim_gap_report(db, g, r.epoch)
                        && let Some(rec) = h.cases()
                    {
                        let detail = json!({
                            "pages":[{"rows":sequence::records(&prior)}, {"rows":sequence::records(&older.rows)}],
                            "decision":{"outcome":"retry","observed_at":r.at,
                                "expected":r.expected,"counted":counted,"page":i,"shift":older.shift,
                                "step":unread_step(db, g, &r.group_state["last_error"]).ok()}
                        });
                        let _ = rec.record(g, "unread_gap", &detail);
                    }
                    return Err(Error::Viewport(GAP.into()));
                }
                if seek {
                    if r.group_state["last_error"] != GAP {
                        return Err(Error::Viewport(GAP.into()));
                    }
                    notice(
                        db,
                        g,
                        None,
                        r.at,
                        "WARN",
                        "缩小翻页步幅后仍未对上屏顶照片，先处理已核实的消息。",
                    )?
                }
                notice(
                    db,
                    g,
                    None,
                    r.at,
                    "INFO",
                    "补读时两屏未能确认连续，保留已经连上的消息",
                )?;
                break;
            };
            all = joined;
            prior = older.rows;
            satisfied = satisfied || batch.enough(&all, &prior);
            count = sequence::mixed_count(&all, prefix, r.expected);
            if satisfied && count.is_some() && !seek && !batch.start(&all)?.1 {
                break;
            }
        }
        h.restore()?;
    }
    batch.expected = count.ok_or_else(|| Error::Viewport(GAP.into()))?;
    batch.finish(all, recovered)
}
fn observations(all: &[Bubble], times: &[String], at: &str) -> Vec<Value> {
    let mut out = Vec::with_capacity(all.len());
    for m in all {
        let t = times.get(m.page).map(String::as_str).unwrap_or(at);
        let mut v = state::observations(&[m.record()], t, m.page).pop().unwrap();
        if m.side != "center" {
            v["clock"] = Value::Null
        }
        out.push(v)
    }
    locator::annotate_clocks(&mut out, at);
    out
}
pub fn view(
    db: &mut Connection,
    r: &Request<'_>,
    h: &mut impl History,
    changes: &mut read_anchor::Changes,
) -> Result<(Vec<Bubble>, bool)> {
    changes.confirmed_unread = None;
    changes.resumed_mixed = false;
    let result = select_view(db, r, h, changes);
    if matches!(&result, Err(Error::Viewport(msg)) if msg == UNCONFIRMED)
        && cases::claim_unconfirmed_report(db, r.group, r.epoch)
        && let Some(rec) = h.cases()
    {
        let view = state::observations(&sequence::records(r.latest), r.at, 0);
        let detail = json!({
            "view": view, "pages": [{"rows": view, "overlap": 0}], "saved": r.saved,
            "decision": {"outcome": "retry", "observed_at": r.at, "bottom": {
                "confirmed": r.bottom.confirmed, "stable": r.bottom.stable,
                "jump_button": r.bottom.jump, "gap_px": r.bottom.gap, "rounds": r.bottom.rounds
            }}
        });
        let _ = rec.record(r.group, "unconfirmed", &detail);
    }
    let (new, first) = result?;
    if new.iter().any(|m| {
        m.page == 0 && m.name_cut() && m.extra["sender_clipped_by_notice"] == true
    }) {
        // The visible messages share their verified names with the copies returned by the join.
        // Only the selected rows are ingested; the adjacent screen supplies identity evidence.
        let adjacent = h.next();
        h.restore()?;
        if let Some(page) = adjacent? {
            sequence::join(page.rows, r.latest, page.shift);
        }
    }
    Ok((new, first))
}

// A badge can arrive before the new image, or the last pass may have
// missed the bottom bubbles. Resolve only a saved, identical raw screen.
const SAME_BADGE: &str = "角标已到，画面仍为上次已读内容，保留未读等待刷新";

fn checked_reread(db: &Connection, r: &Request<'_>, saved: &Value) -> Result<Option<usize>> {
    let Some(old) = saved["cursor_state"]["observations"].as_array() else {
        return Ok(None);
    };
    let Some(last) = old.iter().rfind(|m| m["side"] != "center") else {
        return Ok(None);
    };
    let now = state::observations(&sequence::records(r.latest), r.at, 0);
    let same = |a: &Value, b: &Value| {
        ["side", "kind", "sender", "fingerprint", "text", "y", "cut", "sender_cut"]
            .iter().all(|&k| a[k] == b[k])
            && !crate::cursor::read_quote::conflict(a, b)
            && (a["clock"] == b["clock"] || b["side"] != "center" && b["clock"].is_null())
    };
    let complete = now.len() >= old.len()
        && old.iter().rev().zip(now.iter().rev()).all(|(a, b)| same(a, b));
    let mut prior = old.iter();
    let subset = now.len() < old.len()
        && last["y"].as_i64().is_some_and(|y| y > 0)
        && now.iter().rfind(|m| m["side"] != "center").is_some_and(|m| same(last, m))
        && now.iter().all(|b| prior.any(|a| same(a, b)));
    if complete || subset {
        // Avoid stale/first-read slicing the last already stored student out
        // of its context. Give a delayed paint one normal viewport retry.
        let key = unconfirmed_key(r.group);
        let prior = ledger::kv(db, &key)?.unwrap_or(Value::Null);
        if r.group_state["last_error"] != SAME_BADGE
            || prior["signature"] != r.signature || prior["expected"] != r.expected
            || !prior["last"].as_f64().is_some_and(|t| (0.0..=LAPSED).contains(&(r.epoch - t)))
        {
            put(db, &key, &json!({
                "signature": r.signature, "expected": r.expected, "last": r.epoch,
            }))?;
            return Err(Error::Viewport(SAME_BADGE.into()));
        }
        return Ok(Some(now.len()));
    }
    // When the same question really was repeated, only its previous copy
    // at the exact old vertical position can own the confirmed suffix.
    if let Some(start) = sequence::unread_start(r.latest, r.expected)
        && let Some(i) = now[..start].iter().rposition(|m| m["side"] != "center")
        && last["kind"] == "text" && !s(last, "fingerprint").is_empty()
        && last["cut"] == false && last["sender_cut"] == false
        && (last["side"] == "right" || !s(last, "sender").is_empty())
        && same(last, &now[i])
        && let Some(y) = last["y"].as_i64().filter(|&y| y > 0)
        && now[i + 1..].iter().all(|m| m["y"].as_i64().is_some_and(|n| n > y))
        && now[..i].iter().all(|m| m["y"].as_i64().is_some_and(|n| n < y))
    {
        return Ok(Some(i + 1));
    }
    Ok(None)
}

fn incoming_photo(m: &Bubble) -> bool {
    m.side == "left" && m.kind == "image"
}

// A badge can outlive a withdrawal or be counted twice. Retry the same durable
// boundary twice, then accept only its connected suffix, never a badge-sized
// slice of older history. Successful reads clear this key in record_read.
fn retry_short_photos(db: &Connection, r: &Request<'_>, last: i64, retries: u64) -> Result<()> {
    if retries >= 2 {
        return Ok(());
    }
    put(
        db,
        &unconfirmed_key(r.group),
        &json!({
            "last": r.epoch,
            "short_photos": {"last_id": last, "expected": r.expected, "reads": retries + 1},
        }),
    )?;
    Err(Error::Viewport(SHORT_PHOTOS.into()))
}

fn select_view(
    db: &mut Connection,
    r: &Request<'_>,
    h: &mut impl History,
    changes: &mut read_anchor::Changes,
) -> Result<(Vec<Bubble>, bool)> {
    let g = r.group;
    let tail_all = crate::store::rows(
        db,
        "SELECT id,side,kind,sender,fingerprint,text,seen_at,quote FROM screen_messages WHERE group_name=? AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 600",
        [g],
    )?;
    let tail = record_cards::collapse_cards(&tail_all);
    let enriched = crate::cursor::read_quote::restore(r.saved, &tail);
    let saved = enriched.as_ref();
    let last = tail.first().and_then(|r| r["id"].as_i64()).unwrap_or(0);
    let screen_tail = if reader_data::boundary_matches(db, g, saved, last)? {
        saved["tail"]
            .as_array()
            .filter(|v| !v.is_empty())
            .map(Vec::as_slice)
    } else {
        None
    };
    // A transient old viewport must not turn a previously identified mixed
    // batch into an ordinary timeout. Its identity survives client restarts,
    // while only recent reads on a monotone timeline count toward the budget.
    let prior = ledger::kv(db, &unconfirmed_key(g))?.unwrap_or(Value::Null);
    let batch = &prior["mixed"];
    // Unread counts for an opened batch never shrink (see note_unread).
    // A smaller count or a new durable tail belongs to a different batch.
    let pending = last > 0 && batch["last_id"] == last
        && batch["expected"].as_u64().is_some_and(|n| n > 0 && n <= r.expected as u64);
    let waiting = if (batch.is_null() || pending) && prior["last"].as_f64().is_some_and(|t| {
        (0.0..=LAPSED).contains(&(r.epoch - t))
            && prior["since"].as_f64().is_none_or(|since| since <= t)
    }) {
        &prior
    } else {
        &Value::Null
    };
    if pending {
        let prefix = &batch["prefix"];
        if !r.bottom.confirmed {
            return wait_mixed(db, r, last, waiting, batch["warned"] == true, prefix);
        }
        // This batch was already identified during stale recovery. Confirm its
        // start again before trusting any repeated messages later in the view.
        if let Some(keys) = prefix.as_array().filter(|keys| !keys.is_empty()) {
            let rows = fresh(db, r, h, false, keys, None)?;
            let count = sequence::mixed_count(&rows, keys, r.expected)
                .ok_or_else(|| Error::Viewport(GAP.into()))?;
            if let Some(start) = sequence::unread_start(&rows, count) {
                changes.confirmed_unread = Some(start..rows.len());
                changes.resumed_mixed = true;
            }
            return Ok((rows, true));
        }
    }
    let reactions = h.reactions().filter(|_| r.bottom.confirmed);
    let same_screen = screen_tail.is_some() && !r.signature.is_empty()
        && saved["signature"] == r.signature;
    if same_screen && !pending {
        if r.expected == 0 {
            return Ok((vec![], false));
        }
        if r.bottom.confirmed
            && let Some(start) = checked_reread(db, r, saved)?
        {
            return Ok((r.latest[start..].to_vec(), false));
        }
    }
    let empty = json!({});
    let state = state::from_legacy(if screen_tail.is_some() { saved } else { &empty }, &tail);
    let ledger = ledger::recent(db, g, 60)?;
    // Our bubbles stored only in part are compared by the text we sent.
    let sent_tail = read_anchor::with_sent_text(&tail, &ledger);
    let sent_screen = screen_tail.map(|t| read_anchor::with_sent_text(t, &ledger));
    let unconfirmed_reads = waiting["reads"].as_u64().unwrap_or(0);
    let searched = waiting["searched"] == true;
    let ack = r.st.values["ack_text"].as_str().unwrap_or_default();
    let hours = r.st.values["resync_after_hours"]
        .as_f64()
        .unwrap_or_default();
    let initialized = truthy(&r.group_state["initialized"]);
    let expired = |seen: &str| {
        hours > 0.
            && ledger::event_timestamp(seen).is_some_and(|t| r.epoch - t > hours * 3600.)
    };
    let expired_tail = tail.first().is_some_and(|m| expired(s(m, "seen_at")));
    // Messages a badge counted that no read found (`schedule::owed_key`) lie between the read
    // position and the next badge. For a day, an expired position is then looked for like a
    // recent one, 15 screens up at most, before the read goes on from the latest view.
    let mut note = ledger::kv(db, &schedule::owed_key(g))?;
    if note.as_ref().is_some_and(|v| v["since"].as_f64().is_none_or(|t| r.epoch - t >= 86400.)) {
        db.execute("DELETE FROM kv WHERE key=?", [schedule::owed_key(g)])?;
        note = None;
    }
    let debt = note.is_some();
    // A search is counted when it starts paging, so one a viewport error cut short is not
    // started a fourth time.
    let searches = note.as_ref().and_then(|v| v["searches"].as_u64()).unwrap_or(0);
    let owed = expired_tail && debt && searches < 3;
    let mut stale = expired_tail && !owed;
    let mut searched_out = false;
    // A selected chat can receive a whole series of photos after the first
    // badge or without one. Check page continuity independently of the count.
    let check_path = initialized && last > 0 && !stale;
    let photos = &waiting["short_photos"];
    let photo_retries = if photos["last_id"] == last && photos["expected"] == r.expected {
        photos["reads"].as_u64().unwrap_or(0)
    } else {
        0
    };
    // A failed window capture has not searched any pages. Only real misses
    // at this saved read position advance the 15/30/configured page ladder.
    let fail = if r.group_state["error_count"].as_u64().unwrap_or(0) > 0 {
        let last_id = tail_all.first().and_then(|m| m["id"].as_i64()).unwrap_or(0);
        missed_searches(db, g, last_id)?
    } else {
        0
    };
    // The first screen is known to be at or past the stored messages: the bottom was confirmed,
    // or it shows a time label later than the newest stored one. Without that it may be old
    // history, so the search stays short and the read position is never rebuilt from it.
    let evidence = r.bottom.confirmed || sequence::newer_label(r.latest, &tail, r.at);
    // Reserve time for settling the question and sending the acknowledgement.
    let budget = unconfirmed_budget(r.st);
    let overdue = !evidence
        && unconfirmed_reads >= 3
        && waiting["since"]
            .as_f64()
            .is_some_and(|first| r.epoch >= first + budget);
    let alert = |db: &Connection| {
        notice(
            db,
            g,
            None,
            r.at,
            "ERROR",
            &format!(
                "{g}：等待 {budget:.0} 秒后仍无法确认已在最新消息处，按当前画面重建已读位置，请人工核对有没有漏收或重复收题"
            ),
        )
    };
    let limit = if owed || fail == 0 || !evidence {
        15
    } else if fail == 1 {
        30
    } else {
        r.st.values["history_recovery_pages"]
            .as_u64()
            .unwrap_or(120) as usize
    };
    let mut pages = 0;
    let mut times = vec![r.at.to_owned()];
    let mut all = r.latest.to_vec();
    let mut last_page = all.clone();
    let mut unread_pool = all.clone();
    let mut gap = false;
    let mut replay =
        vec![json!({"rows":state::observations(&sequence::records(&all),r.at,0),"overlap":0})];
    let mut anchor = None;
    macro_rules! record{($kind:expr,$outcome:expr,$done:expr)=>{if let Some(rec)=h.cases(){let skip=reader_data::first_boundary(&sequence::records(r.latest),&tail_all,r.st,r.at,&mut read_anchor::Changes::default());let fallback=all.len()as i64-r.latest.len()as i64+skip as i64-1;
 let detail=json!({"view":observations(&all,&times,r.at),"pages":replay,"saved":saved,"tail":tail,"state":state,"ledger":ledger,"decision":{"outcome":$outcome,"anchor":anchor,"pages":pages,"bottom":{"confirmed":r.bottom.confirmed,"stable":r.bottom.stable,"jump_button":r.bottom.jump,"gap_px":r.bottom.gap,"rounds":r.bottom.rounds},"stale_hours":hours,"ack_text":ack,"exhausted":$done,"observed_at":r.at,"fallback_boundary":fallback}});let _=rec.record(g,$kind,&detail);}}}
    if screen_tail.is_none() && !tail.iter().any(|m| m["side"] != "center") {
        if initialized && (truthy(saved) || !tail.is_empty()) {
            record!("first_read", "no_usable_tail", false)
        }
        return Ok((fresh(db, r, h, false, &[], None)?, true));
    }
    loop {
        let mut photo_gap = false;
        if pages > 0 && !searched_out {
            let Some(page) = h.next()? else {
                pages -= 1;
                if owed {
                    searched_out = true;
                    stale = true;
                    continue;
                }
                break;
            };
            activity(
                db,
                g,
                None,
                &format!("{g}：查找已读位置，第 {pages}/{limit} 屏"),
            )?;
            times.push(page.at.clone());
            let older = &page.rows;
            // A permissive history join can concatenate disconnected pages or
            // collapse two copies of one photo. Check the path to the anchor
            // even if the latest page already satisfied the badge.
            let verify = check_path
                && (photo_retries > 0 || older.iter().chain(&all).any(incoming_photo));
            let filling = r.expected > 0 && sequence::counted(&unread_pool) < r.expected;
            let mut connected_count = None;
            if !gap && (filling || verify) {
                let pool = if filling { &unread_pool } else { &all };
                if let Some(joined) = page.onto(&last_page, pool) {
                    // A measured shift alone can concatenate two disjoint
                    // screens. A batch of images needs an overlapping slot, whole
                    // or cut by the screen edge.
                    if verify && (page.apart || joined.len() < older.len() + pool.len()) {
                        connected_count = Some(sequence::counted(&joined));
                    }
                    if filling {
                        unread_pool = joined;
                    }
                } else {
                    gap = true;
                }
            }
            let prev_len = all.len();
            all = if page.apart {
                [older.as_slice(), &all].concat()
            } else {
                sequence::join(older.clone(), &all, page.shift)
            };
            photo_gap = verify && connected_count != Some(sequence::counted(&all));
            if photo_gap && r.expected >= 2
                || all.len() == prev_len + older.len()
                    && sequence::shared_slot(older, &last_page, page.shift)
            {
                h.restore()?;
                return Err(Error::Viewport(GAP.into()));
            }
            if pages <= 15 {
                replay.push(json!({"rows":state::observations(&sequence::records(older),&page.at,pages),"overlap":older.len()+prev_len-all.len()}))
            }
            last_page = page.rows;
        }
        let visible = sequence::records(&all);
        let mut candidate_changes = read_anchor::Changes::default();
        if pages == 0 && screen_tail.is_some() && let Some(pair) = reactions {
            anchor = crate::cursor::navigation::reactions::anchor(pair, saved, &visible, r.at, r.expected);
        }
        if anchor.is_none() {
            (anchor, candidate_changes) = read_anchor::history_anchor(
                &visible,
                sent_screen.as_deref(),
                &sent_tail,
                r.at,
                ack,
                truthy(&saved["resynced"]),
            );
            if pages == 0 && screen_tail.is_some()
                && let (Some(pair), Some(i)) = (reactions, anchor)
                && let Some(earlier) = crate::cursor::navigation::reactions::repeated_tail(
                    pair, saved, &visible, r.at, i,
                )
            {
                anchor = Some(earlier);
                candidate_changes = read_anchor::Changes::default();
            }
        }
        // A fallback match on a new copy of the old question and reaction
        // cannot overrule the unread count or a conflicting timestamp.
        if (reactions.is_some() || pending || same_screen && r.expected > 0) && let Some(i) = anchor {
            let conflict = screen_tail.is_some() && state["boundary_time"].is_string()
                && observations(&all[..=i], &times, r.at).last().is_some_and(|row| {
                    row["clock"].is_string() && row["clock"] != state["boundary_time"]
                });
            if conflict || sequence::counted(&all[i + 1..]) < r.expected {
                anchor = None;
            }
        }
        let date = anchor.is_some_and(|i| {
            tail.first()
                .is_some_and(|v| sequence::impossible(&all, i, s(v, "seen_at")))
        });
        // Such a first screen without the read position on it is read again shortly instead of
        // paging up or reading from it. After three such reads it searches up to 15 screens; once
        // a search has found nothing it is not repeated, and the read position is not rebuilt
        // from the screen until it is overdue (below). A group never read before reads from the
        // screen after the three reads.
        if pages == 0
            && anchor.is_none()
            && !evidence
            && !overdue
            && (unconfirmed_reads < 3 || searched)
        {
            h.restore()?;
            return unconfirmed(db, g, waiting, r.epoch, searched);
        }
        if anchor.is_none() && !initialized {
            h.restore()?;
            return Ok((fresh(db, r, h, false, &[], None)?, true));
        }
        let first_read = date || anchor.is_none() && stale && (pages == 0 || owed);
        // With a small or missing badge, photos seen only *before* a
        // confirmed boundary must not stall the existing text-only matcher.
        if photo_gap && anchor.is_none_or(|i| all[i + 1..].iter().any(incoming_photo)) {
            h.restore()?;
            return Err(Error::Viewport(GAP.into()));
        }
        if first_read && !evidence && !overdue {
            h.restore()?;
            return unconfirmed(db, g, waiting, r.epoch, searched || searched_out);
        }
        if first_read {
            record!(
                if date { "false_match" } else { "stale" },
                "first_read_latest_view",
                false
            );
            notice(
                db,
                g,
                None,
                r.at,
                if date { "WARN" } else { "INFO" },
                &format!(
                    "{}，按当前画面继续",
                    if date {
                        "已读位置日期倒退"
                    } else {
                        "已读位置超过重同步时限"
                    }
                ),
            )?;
            h.restore()?;
            if date && gap {
                return Err(Error::Viewport(GAP.into()));
            }
            let rows = fresh(
                db,
                r,
                h,
                !date,
                &[],
                (date && pages > 0).then_some(unread_pool),
            )?;
            if !date && initialized
                && let Some(start) = sequence::unread_start(&rows, r.expected)
            {
                if r.bottom.confirmed {
                    changes.confirmed_unread = Some(start..rows.len());
                } else if reader_data::needs_reply_boundary(
                    db, r.st, g, &sequence::records(&rows), &tail_all, start, r.at,
                )? {
                    // Batch::finish may have trimmed the preceding divider.
                    // Recover it only at the same observed page and slot.
                    let prefix = if start == 0 && let Some(i) = r.latest.iter()
                        .position(|m| m.id() == rows[start].id())
                    {
                        sequence::mixed_prefix(r.latest, i)
                    } else {
                        sequence::mixed_prefix(&rows, start)
                    };
                    return wait_mixed(db, r, last, waiting, false, &prefix);
                }
            }
            // The alert says the read went on from this screen, so only once it has.
            if overdue {
                alert(db)?;
            }
            if debt && !date {
                changes.owed = Some(if searched_out {
                    read_anchor::Owed::Missing(pages)
                } else {
                    read_anchor::Owed::Abandoned
                });
            }
            return Ok((rows, true));
        }
        if let Some(i) = anchor {
            h.restore()?;
            // Include the anchor itself when the only visible photo is
            // already read. Never move that boundary backwards to fill a badge.
            if check_path
                && r.expected >= 2
                && (photo_retries > 0 || all[i..].iter().any(incoming_photo))
                && sequence::counted(&all[i + 1..]) < r.expected
                && !overdue
            {
                if !evidence {
                    return unconfirmed(db, g, waiting, r.epoch, searched);
                }
                retry_short_photos(db, r, last, photo_retries)?;
            }
            if pages > 0 {
                notice(
                    db,
                    g,
                    None,
                    r.at,
                    "INFO",
                    &format!(
                        "已读位置：原序列，回查 {pages} 屏，其后 {} 条",
                        all.len() - i - 1
                    ),
                )?
            }
            changes.recalled.append(&mut candidate_changes.recalled);
            changes.reloaded.append(&mut candidate_changes.reloaded);
            // Everything after the read position is taken, what was owed included.
            if debt {
                changes.owed = Some(read_anchor::Owed::Found);
            }
            return Ok((all.split_off(i + 1), false));
        }
        // Once the screen shows the newest stored time label with an earlier one above it, the
        // read position can only be in the pages already seen: stop instead of paging on.
        if pages >= limit || sequence::passed_read_position(&all, &tail, r.at) {
            if owed && !searched_out {
                searched_out = true;
                stale = true;
                continue;
            }
            break;
        }
        if owed && pages == 0 && let Some(mut started) = note.clone() {
            started["searches"] = json!(searches + 1);
            put(db, &schedule::owed_key(g), &started)?;
        }
        pages += 1;
    }
    h.restore()?;
    // A changed frame can lose the teacher's last bubble. Keep the prior
    // on-screen boundary through the exhaustion fallback as well.
    if !gap && r.bottom.confirmed && truthy(&saved["resynced"])
        && let (Some(screen), Some(last)) = (screen_tail, tail.first())
        && let Some(i) = read_anchor::restored_pair(
            &sequence::records(&all), screen, last, r.at, ack, |name| roles::is_staff(r.st,name),
        )
        && sequence::counted(&all[i+1..]) >= r.expected
    {
        return Ok((all.split_off(i+1),false));
    }
    // Without evidence a search that found nothing is one more unconfirmed read, whatever the
    // group's error count, and is not made again before the read is overdue.
    if !evidence && !overdue {
        record!("anchor_not_found", "retry", true);
        return unconfirmed(db, g, waiting, r.epoch, true);
    }
    if fail >= 2 || overdue {
        record!("anchor_not_found", "first_read_latest_view", true);
        notice(
            db,
            g,
            None,
            r.at,
            "WARN",
            &format!("已读位置无法确认，按首次读取规则继续（回查 {pages} 屏）"),
        )?;
        if gap {
            return Err(Error::Viewport(GAP.into()));
        }
        let rows = fresh(db, r, h, false, &[], Some(unread_pool))?;
        if overdue {
            alert(db)?;
        }
        return Ok((rows, true));
    }
    record!("anchor_not_found", "retry", true);
    Err(Error::Navigation(format!(
        "{RELOCATING}（已查找 {pages} 页），保留原读取位置并自动重试"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    const GROUP: &str = "合成读位群";
    const AT: &str = "2026-01-15T12:00:00+09:00";
    const SEEN: &str = "2026-01-15T11:59:00+09:00";

    #[derive(Default)]
    struct Pages {
        older: Option<Older>,
        /// Further screens, the next one last.
        above: Vec<Older>,
        calls: usize,
        restores: usize,
    }

    impl History for Pages {
        fn next(&mut self) -> Result<Option<Older>> {
            self.calls += 1;
            Ok(self.older.take().or_else(|| self.above.pop()))
        }
        fn restore(&mut self) -> Result<()> {
            self.restores += 1;
            Ok(())
        }
        fn clip(&mut self) -> Result<Option<RgbImage>> {
            Ok(None)
        }
        fn cases(&mut self) -> Option<&mut CaseRecorder> {
            None
        }
    }

    fn message(side: &'static str, text: &str) -> ChatMessage {
        ChatMessage {
            side,
            sender: if side == "left" { "合成甲" } else { "" }.into(),
            kind: "text",
            text: text.into(),
            bounds: [20, 0, 156, 32],
            thumb: None,
            fingerprint: fingerprint::text_key(text),
            cut: false,
            sender_cut: false,
            extra: json!({}),
        }
    }

    fn photo(id: u8) -> ChatMessage {
        ChatMessage {
            kind: "image",
            fingerprint: format!("{id:04b}").repeat(64),
            bounds: [20, 0, 156, if id == 8 { 301 } else { 32 }],
            ..message("left", "")
        }
    }

    fn page(mut messages: Vec<ChatMessage>, index: usize) -> Vec<Bubble> {
        for (i, m) in messages.iter_mut().enumerate() {
            m.bounds[1] = 10 + 40 * i as i32;
            m.bounds[3] += m.bounds[1];
        }
        wrap(messages, index)
    }

    // Six already-read photos would make a naive count of the entire view
    // reach eight as soon as just the first two new photos appear.
    fn through(n: u8) -> Vec<ChatMessage> {
        let mut rows: Vec<_> = (9..=14).map(photo).collect();
        rows.push(message("right", "This unique synthetic reply marks the previous read position."));
        rows.extend((1..=n).map(photo));
        rows
    }

    struct ReaderCase {
        store: Store,
        st: Settings,
        saved: Value,
        history: Pages,
        signature: &'static str,
        bottom: BottomEvidence,
        time: f64,
    }

    impl ReaderCase {
        fn new(seen: &str) -> Self {
            let mut st = Settings {
                home: Default::default(),
                values: serde_json::from_str(include_str!("../../settings_defaults.json")).unwrap(),
            };
            st.values.insert("resync_after_hours".into(), json!(3));
            let mut store = Store::open(Path::new(":memory:")).unwrap();
            let db = store.connection_mut();
            db.execute("INSERT INTO groups(name,enabled,initialized) VALUES(?,1,1)", [GROUP])
                .unwrap();
            let old = page(through(0), 0);
            for m in &old {
                db.execute(
                    "INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,role,seen_at)
                     VALUES(?,?,?,?,?,?,?,?)",
                    params![GROUP, m.side, m.sender, m.kind, m.fingerprint, m.text,
                        if m.side == "left" { "student" } else { "teacher" }, seen],
                )
                .unwrap();
            }
            reader_data::save_boundary(db, GROUP, &sequence::records(&old), seen, "old", false)
                .unwrap();
            let saved = ledger::kv(db, &format!("read_boundary:{GROUP}")).unwrap().unwrap();
            Self {
                store,
                st,
                saved,
                history: Pages::default(),
                signature: "changed",
                bottom: BottomEvidence {
                    confirmed: true,
                    stable: true,
                    jump: false,
                    gap: Some(33),
                    rounds: 1,
                },
                time: ledger::event_timestamp(AT).unwrap(),
            }
        }

        fn look(
            &mut self,
            latest: &[Bubble],
            expected: usize,
        ) -> Result<(Result<(Vec<Bubble>, bool)>, read_anchor::Changes)> {
            let db = self.store.connection_mut();
            let group = rows(db, "SELECT * FROM groups WHERE name=?", [GROUP])?.pop().unwrap();
            let request = Request {
                st: &self.st,
                group: GROUP,
                latest,
                at: AT,
                epoch: self.time,
                expected,
                signature: self.signature,
                bottom: self.bottom,
                saved: &self.saved,
                previous: 0,
                group_state: &group,
            };
            let mut changes = read_anchor::Changes::default();
            let result = view(db, &request, &mut self.history, &mut changes);
            record_read(db, GROUP, result.as_ref().err(), self.time, AT)?;
            self.time += 10.;
            Ok((result, changes))
        }

        fn read(&mut self, latest: &[Bubble], expected: usize) -> Result<Vec<Bubble>> {
            let (result, changes) = self.look(latest, expected)?;
            let db = self.store.connection_mut();
            assert!(changes.recalled.is_empty() && changes.reloaded.is_empty());
            assert!(changes.confirmed_unread.is_none());
            let saved = ledger::kv(db, &format!("read_boundary:{GROUP}"))?.unwrap_or(Value::Null);
            assert_eq!(saved, self.saved);
            let (new, first) = result?;
            assert!(!first);
            Ok(new)
        }

        fn retry(&mut self, latest: &[Bubble], expected: usize, reason: &str) {
            let error = self.read(latest, expected).err().expect("expected a retained boundary");
            assert!(matches!(&error, Error::Viewport(s) if s == reason), "{error}");
        }
    }

    fn assert_photos(rows: &[Bubble], n: u8) {
        assert_eq!(rows.len(), usize::from(n));
        for (id, m) in (1..=n).zip(rows) {
            assert!(incoming_photo(m) && m.text.is_empty());
            assert_eq!(m.fingerprint, photo(id).fingerprint);
        }
    }

    #[test]
    fn fs_read_138_photo_suffix() {
        let mut case = ReaderCase::new(SEEN);
        case.retry(&page(through(2), 0), 8, SHORT_PHOTOS);
        let step = unread_step(case.store.connection(), GROUP, &json!(SHORT_PHOTOS)).unwrap();
        assert_eq!(step, 1);
        // A transient repaint can omit every new photo.
        case.retry(&page(through(0), 0), 8, SHORT_PHOTOS);
        let recovered = case.read(&page(through(8), 0), 8).unwrap();
        assert_photos(&recovered, 8);
        assert_eq!(case.history.calls, 0);
        let pending = ledger::kv(case.store.connection(), &unconfirmed_key(GROUP)).unwrap();
        assert!(pending.is_none());

        // An open chat may gain photos without another badge. Exercise
        // the durable matcher without a cached on-screen boundary.
        let mut appended = ReaderCase::new(SEEN);
        appended.saved = Value::Null;
        appended.store.connection().execute(
            "DELETE FROM kv WHERE key=?", [format!("read_boundary:{GROUP}")],
        ).unwrap();
        assert_photos(&appended.read(&page(through(8), 0), 2).unwrap(), 8);
    }

    #[test]
    fn fs_read_139_photo_gap() {
        let mut case = ReaderCase::new(SEEN);
        let latest = page(vec![photo(7), photo(8)], 0);
        for expected in [8, 2] {
            case.history.older = Some(Older {
                rows: page(through(6), 1),
                shift: None,
                apart: false,
                at: AT.into(),
            });
            case.retry(&latest, expected, GAP);
        }
        // The same photo at two disjoint measured slots is not an overlap.
        let older = page(through(7), 1);
        let delta = older.last().unwrap().bounds[1] - latest[0].bounds[1];
        for shift in [delta + 40, delta] {
            case.history.older = Some(Older {
                rows: older.clone(),
                shift: Some(shift),
                apart: false,
                at: AT.into(),
            });
            if shift == delta {
                assert_photos(&case.read(&latest, 8).unwrap(), 8);
            } else {
                case.retry(&latest, 8, GAP);
            }
        }
        assert_eq!((case.history.calls, case.history.restores), (4, 4));
    }

    #[test]
    fn fs_read_147_disconnected_photos_with_a_small_or_missing_badge() {
        for expected in [1, 0] {
            let mut case = ReaderCase::new(SEEN);
            let latest = page(vec![photo(7), photo(8)], 0);
            // The first read saw the anchor and only photos 1..=5.
            // An open chat need not display a badge for the rest.
            for shift in [None, Some(520)] {
                case.history.older = Some(Older {
                    rows: page(through(5), 1),
                    shift,
                    apart: false,
                    at: AT.into(),
                });
                case.retry(&latest, expected, GAP);
            }

            let older = page(through(7), 1);
            let delta = older.last().unwrap().bounds[1] - latest[0].bounds[1];
            case.history.older = Some(Older {
                rows: older,
                shift: Some(delta),
                apart: false,
                at: AT.into(),
            });
            assert_photos(&case.read(&latest, expected).unwrap(), 8);
            assert_eq!((case.history.calls, case.history.restores), (3, 3));
        }
    }

    #[test]
    fn fs_read_154_stale_cursor_needs_a_real_overlap_for_an_incomplete_photo_batch() {
        let mut case = ReaderCase::new("2026-01-15T08:59:59+09:00");
        let latest = page(vec![photo(7), photo(8)], 0);
        case.history.older = Some(Older {
            rows: page(through(5), 1),
            shift: Some(520),
            apart: false,
            at: AT.into(),
        });
        case.retry(&latest, 8, GAP);
        assert_eq!(case.history.calls, 1);
    }

    #[test]
    fn fs_read_165_tall_photos_cut_on_every_screen_do_not_stop_the_search() {
        // 测试1群, 2026-12-19: between two photos taller than half the chat there are screens
        // with no whole message. Two such screens lie between the photos here, then comes the
        // screen with the read position.
        let screen = |rows: Vec<ChatMessage>, index: usize, apart: bool| Older {
            rows: page(rows, index),
            shift: Some(139),
            apart,
            at: AT.into(),
        };
        let above = |apart: bool| {
            let last = screen(through(0), 5, true);
            vec![last, screen(vec![], 4, true), screen(vec![photo(1)], 3, apart),
                screen(vec![], 2, apart), screen(vec![], 1, true)]
        };
        let latest = page(vec![photo(2)], 0);
        for (seen, expected) in [(SEEN, 2), (SEEN, 1), (SEEN, 0), ("2026-01-15T08:59:59+09:00", 2)] {
            let mut case = ReaderCase::new(seen);
            case.history.above = above(true);
            let (rows, first) = case.look(&latest, expected).unwrap().0.unwrap();
            assert_photos(&rows, 2);
            assert_eq!((first, case.history.calls), (seen != SEEN, 5), "{seen} {expected}");

            // Screens that were not shown to follow each other still keep the position.
            let mut case = ReaderCase::new(seen);
            case.history.above = above(false);
            let error = case.look(&latest, expected).unwrap().0.err().unwrap();
            assert!(matches!(&error, Error::Viewport(s) if s == GAP), "{error}");
        }

        // A time label is the only thing both screens show whole: it is one label.
        let label = || message("center", "14:11");
        let moved = |index: usize, rows: Vec<ChatMessage>, y: i32| {
            let mut rows = page(rows, index);
            for m in &mut rows {
                let m = std::sync::Arc::make_mut(&mut m.message);
                (m.bounds[1], m.bounds[3]) = (y, y + 11);
            }
            rows
        };
        let mut case = ReaderCase::new(SEEN);
        case.history.above = vec![screen(through(0), 2, true), Older { rows: moved(1, vec![label()], 339), shift: Some(139), apart: false, at: AT.into() }];
        let mut latest = moved(0, vec![label()], 200);
        latest.extend(page(vec![photo(2)], 0));
        let rows = case.read(&latest, 1).unwrap();
        assert_eq!(rows.iter().map(|m| m.side).collect::<Vec<_>>(), ["center", "left"]);

        // The same picture sent twice stays two messages.
        let mut case = ReaderCase::new(SEEN);
        case.history.above = above(true);
        let rows = case.read(&page(vec![photo(1)], 0), 2).unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn fs_read_162_an_expired_position_is_looked_for_while_messages_are_owed() {
        use read_anchor::Owed;
        const EXPIRED: &str = "2026-01-15T08:59:59+09:00";
        let question = |n: u8| message("left", &format!("Synthetic question {n} about one English sentence."));
        let texts = |rows: &[Bubble]| rows.iter().map(|m| m.text.clone()).collect::<Vec<_>>();
        let wanted = |from: u8| (from..=3).map(|n| question(n).text).collect::<Vec<_>>();
        let owed = schedule::owed_key(GROUP);
        // Questions 2 and 3 are what the new badge counts. One screen up: the read position
        // (or, with `position` false, other messages) and question 1.
        let screens = |position: bool| {
            let latest = page(vec![question(2), question(3)], 0);
            let mut above = if position { through(0) } else { vec![question(8), question(9)] };
            above.extend([question(1), question(2)]);
            let older = page(above, 1);
            let shift = older.last().unwrap().bounds[1] - latest[0].bounds[1];
            (latest, Older { rows: older, shift: Some(shift), apart: false, at: AT.into() })
        };
        let case = |note: Option<Value>, position: bool| {
            let mut case = ReaderCase::new(EXPIRED);
            if let Some(mut note) = note {
                note["since"] = json!(case.time - note["since"].as_f64().unwrap());
                put(case.store.connection(), &owed, &note).unwrap();
            }
            let (latest, older) = screens(position);
            case.history.older = Some(older);
            let (result, changes) = case.look(&latest, 2).unwrap();
            let (rows, first) = result.unwrap();
            (case, texts(&rows), first, changes.owed)
        };
        let note = |case: &ReaderCase| ledger::kv(case.store.connection(), &owed).unwrap();
        let closed = |case: &ReaderCase, outcome: &Option<Owed>| -> Option<String> {
            let db = case.store.connection();
            schedule::settle_owed(db, GROUP, outcome.as_ref(), AT).unwrap();
            assert!(ledger::kv(db, &owed).unwrap().is_none());
            db.query_row("SELECT text FROM events WHERE level='WARN' ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
                .optional()
                .unwrap()
        };

        // A badge counted question 1 and three re-reads never showed it. Hours later it is on
        // the screen above the new ones: the read position is found one screen up.
        let (found, rows, first, outcome) = case(Some(json!({"missing":1,"since":10800.})), true);
        assert_eq!((rows, first, found.history.calls), (wanted(1), false, 1));
        assert_eq!(outcome, Some(Owed::Found));
        // The note outlives the search: a read that fails before it is stored looks again.
        assert_eq!(note(&found).unwrap()["searches"], 1);
        assert_eq!(closed(&found, &outcome), None);

        // With nothing owed the same screens are read from the latest view, as before. The one
        // page up is only the usual look for where this student's turn begins.
        let (plain, rows, first, outcome) = case(None, true);
        assert_eq!((rows, first, plain.history.calls, outcome), (wanted(2), true, 1, None));

        // The position is not in the pages above: one search, then the latest view and a warning.
        let (lost, rows, first, outcome) = case(Some(json!({"missing":1,"since":10800.})), false);
        assert_eq!((rows, first, lost.history.calls), (wanted(2), true, 3));
        assert_eq!(outcome, Some(Owed::Missing(1)));
        assert!(closed(&lost, &outcome).unwrap().contains("回查 1 屏仍未找到"));

        // Three searches that a viewport error cut short are not followed by a fourth.
        let (given_up, rows, first, outcome) = case(Some(json!({"missing":1,"since":10800.,"searches":3})), true);
        assert_eq!((rows, first, given_up.history.calls), (wanted(2), true, 1));
        assert_eq!(outcome, Some(Owed::Abandoned));
        assert!(closed(&given_up, &outcome).unwrap().contains("三次回查都没能翻完"));

        // A note older than a day is dropped and starts no search.
        let (old, rows, first, outcome) = case(Some(json!({"missing":1,"since":86401.})), true);
        assert_eq!((rows, first, old.history.calls, outcome), (wanted(2), true, 1, None));
        assert!(note(&old).is_none());
    }

    #[test]
    fn fs_read_150_old_photos_do_not_block_a_new_single_text() {
        for expected in [0, 1] {
            let mut case = ReaderCase::new(SEEN);
            let text = "A long unique synthetic question about an English sentence.";
            let latest = page(vec![message("left", text)], 0);
            let mut older = through(0);
            older.push(message("left", text));
            case.history.older = Some(Older {
                rows: page(older, 1),
                shift: Some(-1),
                apart: false,
                at: AT.into(),
            });
            let rows = case.read(&latest, expected).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].text, text);
            assert_eq!((case.history.calls, case.history.restores), (1, 1));
        }
    }

    #[test]
    fn fs_read_140_badge_surplus() {
        let mut case = ReaderCase::new(SEEN);
        let mut shown = through(2);
        shown.extend([
            message("center", "11:59"),
            message("center", "你撤回了一条消息"),
            message("center", "合成甲撤回了一条消息"),
        ]);
        let latest = page(shown, 0);
        case.retry(&latest, 4, SHORT_PHOTOS);
        case.retry(&latest, 5, SHORT_PHOTOS);
        case.bottom.confirmed = false;
        case.bottom.gap = Some(392);
        case.retry(&latest, 5, UNCONFIRMED);
        case.bottom.confirmed = true;
        case.bottom.gap = Some(33);
        case.signature = "repaint";
        case.retry(&latest, 5, SHORT_PHOTOS);
        let new = case.read(&latest, 5).unwrap();
        assert_eq!(new.len(), 5);
        assert_eq!(sequence::counted(&new), 3);
        assert_photos(&new[..2], 2);
        assert_eq!(case.history.calls, 0);
        let mut exact = ReaderCase::new(SEEN);
        assert_eq!(exact.read(&latest, 3).unwrap().len(), 5);
    }

    #[test]
    fn fs_read_141_expiry_and_same_screen() {
        let latest = page(through(2), 0);
        let mut at_limit = ReaderCase::new("2026-01-15T09:00:00+09:00");
        at_limit.retry(&latest, 8, SHORT_PHOTOS);
        let mut expired = ReaderCase::new("2026-01-15T08:59:59+09:00");
        assert_photos(&expired.read(&latest, 8).unwrap(), 2);
        assert_eq!(expired.history.calls, 0);
        let mut same = ReaderCase::new(SEEN);
        same.signature = "old";
        let old = page(through(0), 0);
        same.retry(&old, 8, SAME_BADGE);
        assert!(same.read(&old, 8).unwrap().is_empty());
        assert_eq!(same.history.calls, 0);
        let mut unconfirmed = ReaderCase::new(SEEN);
        unconfirmed.bottom.confirmed = false;
        unconfirmed.bottom.gap = Some(392);
        for _ in 0..3 {
            unconfirmed.retry(&latest, 8, UNCONFIRMED);
        }
        assert_eq!(unconfirmed.history.calls, 0);
        unconfirmed.bottom.confirmed = true;
        unconfirmed.bottom.gap = Some(33);
        unconfirmed.retry(&latest, 8, SHORT_PHOTOS);
    }
}
