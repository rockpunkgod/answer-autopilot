//! Fetch and bind reference editions to the originals associated with the current plan.
use super::{bank, journal, matching, provider, trust};
use crate::{
    answer_flow::{evidence::align, keys},
    config::{Settings, truthy},
    planning::{is_objective, quoted::review_kind},
};
use answer_vision::{detector::PageOcr, paper};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
};
mod erase;
mod local_print;
mod print_search;
mod public;
use super::{KeywordBudget, candidate_links, keyword_budget_revision, lookup, wall_now};
use rusqlite::Connection;
use std::time::{Duration, Instant};

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn wanted(q: &Value, tasks: &[Value]) -> Option<BTreeSet<i64>> {
    let mut numbers = BTreeSet::new();
    let mut needed = false;
    for t in tasks {
        if is_objective(text(t, "type"))
            || (!items(&t["images"]).is_empty() && is_objective(review_kind(t)))
        {
            needed = true;
            numbers.extend(items(&t["images"]).iter().filter_map(Value::as_i64));
        }
    }
    if !needed {
        return None;
    }
    let ctx = &q["context_plan"];
    if matches!(text(ctx, "scope"), "all_batch" | "remaining_batch") {
        for p in items(&q["image_catalog"]) {
            if items(&ctx["source_question_ids"]).contains(&p["question_id"])
                && let Some(n) = p["image_number"].as_i64()
            {
                numbers.insert(n);
            }
        }
    }
    Some(numbers)
}

fn read_first(
    native: impl FnOnce() -> Option<Value>,
    cached: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    native().or_else(cached)
}

// Only an exact original with the complete, checked print can stand in
// for a separate erase attempt. Shadow candidates are never evidence.
fn full_print(reader: &str, mode: &str, page: &Value) -> bool {
    matches!(reader, "joint" | "local")
        && matches!(mode, "on" | "supplement")
        && items(&page["matches"])
            .iter()
            .any(|m| m["verified_print"] == true && m["exact_photo"] == true)
}

fn derivative(st: &Settings, hash: &str, raw: &str) -> Option<Value> {
    // Only a historical local reading with both file hashes intact can
    // supplement the raw page. Do not trust or return a stored image path.
    let root = st.home.join("print-text");
    let key = journal::sha(format!(
        "print-v2:{}:{hash}",
        st.values["local_model"].as_str().unwrap_or("")
    ));
    let entry: Value =
        serde_json::from_slice(&fs::read(root.join(format!("{key}.json"))).ok()?).ok()?;
    let observed = text(&entry, "text");
    if entry["status"] != "CLEANED"
        || entry["original_sha256"] != hash
        || !local_print::preserves(raw, observed)
        || entry["processed_sha256"]
            != journal::sha(fs::read(root.join(format!("{key}.png"))).ok()?)
    {
        return None;
    }
    Some(
        json!({"reader":"本机复读缓存","original_sha256":hash,"reused":true,"status":"CLEANED","text":observed}),
    )
}

#[derive(Default)]
struct Evidence {
    references: Vec<Value>,
    keys: Vec<Value>,
    cleaned: Vec<Value>,
}

// Preserve the local print verdict even if an original reread succeeds.
fn second_read(
    record: &mut Value,
    cached: Option<Value>,
    erased: Option<Result<Value, String>>,
    local: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    cached.or_else(|| {
        if let Some(result) = erased {
            match result {
                Ok(value) if value["status"] == "CLEANED" => return Some(value),
                Ok(value) => record["handwriting_erase"] = value,
                Err(error) => {
                    record["handwriting_erase"] = json!({"status":"FAILED","error":error})
                }
            }
        }
        local()
    })
}

/// Only try an extra OCR pass early when a unique complete edition can be
/// verified. Discard an unverified alternate and keep the original fallback.
fn read_joint<T>(
    record: &mut Value,
    engine: &mut T,
    raw: &str,
    candidates: &[Value],
    mut local: impl FnMut(&mut T, bool) -> Option<Value>,
    erase: impl FnOnce(&mut T) -> Result<Value, String>,
) -> Option<Value> {
    if local_print::eligible_edition(raw, candidates) {
        let early = local(engine, true);
        if let Some(layer) = &early
            && local_print::confirms_edition(raw, text(layer, "text"), candidates)
        {
            record["local_print_verified"] = true.into();
            return early;
        }
    }
    second_read(record, None, Some(erase(engine)), || local(engine, false))
}

struct Edition<'a> {
    candidates: &'a [Value],
    matches: &'a [Value],
    keys: &'a Value,
    analyses: &'a Value,
}

fn bind(
    out: &mut Evidence,
    record: &mut Value,
    seen: &mut HashSet<String>,
    raw: &str,
    edition: Edition,
) {
    let number = record["image"].clone();
    let additional = print_search::other_passages(raw, edition.candidates, edition.matches);
    for found in edition.matches.iter().chain(&additional) {
        let id = text(found, "candidate_id");
        let Some(c) = edition.candidates.iter().find(|v| v["hint_id"] == id) else {
            continue;
        };
        let identity = journal::sha(text(c, "text"));
        if !seen.insert(identity.clone()) {
            continue;
        }
        let aligned = align::align(c, raw);
        let layout_only = found["layout_view"] == true && !print_search::exact_labels(c, &aligned);
        let conflict =
            print_search::option_conflict(c, raw) || print_search::label_conflict(c, &aligned);
        let gap = print_search::passage_gap(raw, c);
        if conflict || gap || layout_only || found["fragment_only"] == true {
            // Never feed a different edition's choices or solution into the
            // answer flow. Only retain text independently visible on this page.
            let observed = print_search::observed_excerpt(raw, c);
            if !observed.is_empty()
                && !out
                    .references
                    .iter()
                    .any(|r| r["image"] == number && r["text"] == observed)
            {
                out.references.push(json!({"source":"同页原文片段","image":number,
                    "text":observed,"supplemental":true,"print_fragment":true,"scope_passage":observed,
                    "mapping":"仅逐字核对原文，题号和选项看原图"}));
            }
            if !record["print_only"].is_array() {
                record["print_only"] = json!([]);
            }
            record["print_only"].as_array_mut().unwrap().push(json!({
                "candidate_id":id,"option_conflict":conflict,"passage_gap":gap,"excerpt":!observed.is_empty()
            }));
            continue;
        }
        let body = text(&aligned, "text");
        let passage = c["passage"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(text(c, "text"));
        let kind = c["verified_kind"].as_str().unwrap_or_else(|| {
            ["阅读理解", "七选五", "语法填空", "完形填空"]
                .into_iter()
                .find(|k| text(c, "text").trim_start().starts_with(k))
                .unwrap_or("")
        });
        let mut evidence = found.clone();
        if !body.is_empty() {
            out.references.push(json!({"source":"图片目录","image":number,"candidate_id":id,"text":body,
            "mapping":aligned["note"],"reason":found["reason"],"reordered":aligned["reordered"],"paper_kind":kind,
            "scope_passage":passage.chars().take(600).collect::<String>()}));
        }
        if let Some(raw_key) = edition.keys[id].as_str().filter(|s| !s.is_empty()) {
            let mut student = json!({});
            let mut sources = json!({});
            for (n, v) in keys::parse_key(raw_key).as_object().into_iter().flatten() {
                let a = &aligned["anchors"][n];
                let printed = a["number"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| a["number"].as_i64().map(|n| n.to_string()));
                let Some(printed) = printed.filter(|n| n.parse::<u32>().is_ok()) else {
                    continue;
                };
                let letter = v.as_str().unwrap_or_default().trim().to_ascii_uppercase();
                let Some(label) = a["labels"][&letter]
                    .as_str()
                    .filter(|l| l.len() == 1 && "ABCDEFG".contains(*l))
                else {
                    continue;
                };
                if student.get(&printed).is_some() {
                    let conflict =
                        json!({"paper":identity,"original":n,"proposed":printed,"answer":label});
                    if !record["mapping_conflicts"].is_array() {
                        record["mapping_conflicts"] = json!([]);
                    }
                    record["mapping_conflicts"]
                        .as_array_mut()
                        .unwrap()
                        .push(conflict);
                    continue;
                }
                student[&printed] = label.into();
                sources[n] = json!(printed.parse::<u32>().unwrap());
            }
            evidence["answer_key"] = raw_key.into();
            evidence["student_key"] = student.clone();
            out.keys.push(json!({"image":number,"candidate_id":id,"key":raw_key,"student_key":student,
                "source_numbers":sources,"paper_kind":kind,"analysis":text(edition.analyses,id),"passage":passage.chars().take(600).collect::<String>()}));
        }
        record["matches"].as_array_mut().unwrap().push(evidence);
    }
}

pub fn run(
    ocr: &mut PageOcr,
    st: &Settings,
    q: &mut Value,
    tasks: &[Value],
    verified: &Path,
    db: &Connection,
) -> Result<Option<Value>, String> {
    collect_sources(ocr, st, q, tasks, verified, db, false)
}
fn allows_live_search(health: &Value) -> bool {
    health["online"] == true
}

pub fn collect_sources(
    ocr: &mut PageOcr,
    st: &Settings,
    q: &mut Value,
    tasks: &[Value],
    verified: &Path,
    db: &Connection,
    cache_only: bool,
) -> Result<Option<Value>, String> {
    let reader = st.values["print_reader"].as_str().unwrap_or("local");
    let search = truthy(&st.values["zyb_enabled"]);
    let scope = if search {
        crate::worker::writing::images::Scope::for_submission(db, q, tasks, cache_only)
    } else {
        Default::default()
    };
    let Some(numbers) = wanted(q, tasks) else {
        return Ok(None);
    };
    let mut local = Vec::new();
    let mut selection = Vec::new();
    for photo in items(&q["image_catalog"]) {
        if !photo["image_number"]
            .as_i64()
            .is_some_and(|n| numbers.contains(&n))
        {
            continue;
        }
        if search && scope.searchable(photo) {
            selection.push(photo);
        } else {
            // Local print separation is independent of search and credentials.
            // A mixed sheet can still supply objective text without being sent.
            let path = Path::new(text(photo, "image_path"));
            if !text(photo, "text").trim().is_empty()
                && fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= 32 * 1024 * 1024)
                && let Ok(bytes) = fs::read(path)
                && let Some(mut layer) =
                    local_print::reread(ocr, &bytes, &journal::sha(&bytes), text(photo, "text"))
            {
                layer["image"] = photo["image_number"].clone();
                layer["original_text"] = photo["text"].clone();
                local.push(layer);
            }
        }
    }
    if selection.is_empty() {
        if !local.is_empty() {
            q["cleaned_images"] = local.into();
        }
        if !search || scope.any() {
            return Ok(None);
        }
        return Ok(Some(
            json!({"status":"NO_IMAGE","note":"没有题图，按学生文字继续","images":[]}),
        ));
    }
    let mode = st.values["paper_bank_mode"].as_str().unwrap_or("shadow");
    let mut bank = if mode == "off" {
        None
    } else {
        bank::open(&st.home, verified).ok()
    };
    let mut bank_unavailable = mode != "off" && bank.is_none();
    let online = !cache_only && allows_live_search(&crate::service::health::search(&st.home));
    let cfg = provider::ZybConfig {
        enabled: true,
        allow_image_upload: true,
        max_images: 1,
        timeout_seconds: st.values["zyb_timeout_seconds"].as_f64().unwrap_or(30.),
        ..Default::default()
    };
    let recheck = trust::Recheck {
        home: &st.home,
        db,
        config: &cfg,
    };
    let mut records = Vec::new();
    let mut out = Evidence {
        cleaned: local,
        ..Default::default()
    };
    for &photo in &selection {
        let number = photo["image_number"].clone();
        let mut record = json!({"image":number,"source":"图片目录","status":"NO_ORIGINAL","matches":[],"candidates":[]});
        let path = Path::new(text(photo, "image_path"));
        if !path.is_file() {
            records.push(record);
            continue;
        }
        let attempt = (|| -> Result<(), String> {
            let bytes = fs::read(path).map_err(|e| e.to_string())?;
            let hash = journal::sha(&bytes);
            if !scope.permits_snapshot(photo, &hash) {
                return Err("混合卷面原图已变化，本轮保留本地题面".into());
            }
            record["image_sha256"] = hash.clone().into();
            record["objective_original"] = true.into();
            let raw = text(photo, "text");
            let snap = json!({"attachments":[{"path":path,"sha256":hash}]});
            let response = provider::search_originals(
                &snap,
                &cfg,
                &st.home.join("zyb-search"),
                None,
                !online,
                false,
            )?;
            let data = &response["images"][0];
            if !data["error"].is_null() {
                record["error"] = data["error"].clone();
                if data["error"] == provider::LOGIN_REQUIRED {
                    recheck.refused(provider::LOGIN_REQUIRED);
                }
            }
            let mut candidates = items(&data["question_candidates"]).to_vec();
            let mut answer_keys = data["answer_keys"].as_object().cloned().unwrap_or_default();
            let mut analyses = data["answer_analyses"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            record["candidates"] = json!(candidates);
            let (mut matches, mut longest) = matching::confirm(raw, &candidates);
            if !cache_only
                && let Some(candidate) = matches.first().and_then(|m| {
                    candidates
                        .iter()
                        .find(|c| c["hint_id"] == m["candidate_id"])
                })
            {
                // A cached match can serve as a future reference, but only a
                // fresh provider response proves the present service recovered.
                recheck.remember(
                    json!({"path":path,"sha256":hash,"text":candidate["text"],
                           "question":q["id"],"image":number,"objective_original":true}),
                    (data["persistent_search"]["reused"] == false).then_some(longest),
                );
            }
            if online
                && !candidates.is_empty()
                && matches.is_empty()
                && longest < 40
                && record["error"].is_null()
            {
                let check = recheck.check(scope.any());
                record["search_check"] = check.clone();
                if check["verdict"] == "degraded" {
                    record["search_degraded"] = true.into();
                    trust::forget(&st.home, data, &hash);
                }
            }
            let bank_page = bank.as_ref().and_then(|db| {
                bank::find(db, raw, &hash, None, false)
                    .inspect_err(|_| bank_unavailable = true)
                    .ok()
            });
            let mut second = String::new();
            let mut layer = None;
            if matches.is_empty()
                && bank_page
                    .as_ref()
                    .is_some_and(|p| full_print(reader, mode, p))
            {
                record["matched_on"] = "本机已核对整页印刷文字".into();
            } else if matches.is_empty()
                && let Some((mut found, n)) =
                    print_search::locate_print(ocr, &bytes, raw, &candidates, longest)
            {
                for hit in &mut found {
                    hit["layout_view"] = true.into();
                }
                record["matched_on"] = "本机分栏复核".into();
                longest = longest.max(n);
                matches = found;
            } else if matches.is_empty() {
                let original = |ocr: &mut PageOcr, alternate: bool| {
                    if !local_print::supported(&bytes) {
                        return None;
                    }
                    let (value, label) = if alternate {
                        (local_print::alternate(ocr, &bytes)?, "本机异尺度复核")
                    } else {
                        (
                            paper::original_text_from_bytes(ocr, &bytes).ok()?,
                            "原图本地复读",
                        )
                    };
                    (!value.is_empty()
                        && value != raw
                        && (alternate
                            || raw.trim().is_empty()
                            || local_print::preserves(raw, &value)))
                    .then(|| json!({"reader":label,"text":value,"original_sha256":hash}))
                };
                let mut print = local_print::Page::new(&bytes, &hash);
                layer = read_joint(&mut record, ocr, raw, &candidates, original, |ocr| {
                    let layer = read_first(|| print.read(ocr, raw), || derivative(st, &hash, raw));
                    Ok(layer.unwrap_or_else(|| {
                        json!({
                            "status":"ORIGINAL", "reader":"本机复读保留原图", "original_sha256":hash
                        })
                    }))
                });
                if let Some(r) = &layer {
                    second = text(r, "text").to_owned();
                }
                if !second.is_empty() {
                    let (retry, n) = matching::confirm(&second, &candidates);
                    if !retry.is_empty() {
                        matches = retry;
                        record["matched_on"] = "同页第二次读取".into();
                    }
                    longest = longest.max(n);
                }
                let mut again = None;
                if matches.is_empty() && erase::eligible(reader, &candidates, longest) {
                    match erase::retry(&print, &cfg, &st.home.join("zyb-search"), !online, None) {
                        Ok(value) => again = value,
                        Err(_) => record["erased_search"] = json!({"status":"UNAVAILABLE"}),
                    }
                }
                if let Some(again) = again {
                    let info = &again["images"][0];
                    let more = items(&info["question_candidates"]);
                    record["erased_search"] = json!({"status":again["status"],"candidates":more.len(),"render":again["render"]});
                    if !more.is_empty() {
                        let (mut found, mut n) = matching::confirm(raw, more);
                        if found.is_empty() && !second.is_empty() {
                            let (retry, run) = matching::confirm(&second, more);
                            found = retry;
                            n = n.max(run);
                        } else if !found.is_empty() {
                            record["matched_on_original"] = true.into();
                        }
                        if found.is_empty()
                            && let Some((mut hits, run)) =
                                print_search::locate_print(ocr, &bytes, raw, more, n)
                        {
                            for hit in &mut hits {
                                hit["layout_view"] = true.into();
                            }
                            record["matched_on_original"] = true.into();
                            found = hits;
                            n = n.max(run);
                        }
                        longest = longest.max(n);
                        for c in more {
                            if let Some(old) =
                                candidates.iter_mut().find(|v| v["hint_id"] == c["hint_id"])
                            {
                                *old = c.clone();
                            } else {
                                candidates.push(c.clone());
                            }
                        }
                        record["candidates"] = json!(candidates);
                        if !found.is_empty() {
                            matches = found;
                            record["matched_on"] = "去手写后重搜".into();
                        }
                        if let Some(values) = info["answer_keys"].as_object() {
                            answer_keys.extend(values.clone());
                        }
                        if let Some(values) = info["answer_analyses"].as_object() {
                            analyses.extend(values.clone());
                        }
                    }
                    if record["search_degraded"] == true
                        && matches.is_empty()
                        && let Some(clean_hash) = again["render"]["processed_sha256"].as_str()
                    {
                        trust::forget(&st.home, info, clean_hash);
                    }
                }
            }
            record["longest_run"] = longest.into();
            // Second readings can find the source, but the original remains
            // authoritative for passage gaps, labels and answer binding.
            if layer.as_ref().is_some_and(|r| r["partial"] == true)
                && record["matched_on_original"] != true
            {
                for hit in &mut matches {
                    hit["fragment_only"] = true.into();
                }
            }
            let mut seen = HashSet::new();
            bind(
                &mut out,
                &mut record,
                &mut seen,
                raw,
                Edition {
                    candidates: &candidates,
                    matches: &matches,
                    keys: &answer_keys.into(),
                    analyses: &analyses.into(),
                },
            );
            if let Some(b) = bank_page {
                record["bank_matches"] = b["matches"].clone();
                if matches!(mode, "on" | "supplement") {
                    record["bank_candidates"] = b["candidates"].clone();
                    bind(
                        &mut out,
                        &mut record,
                        &mut seen,
                        raw,
                        Edition {
                            candidates: items(&b["candidates"]),
                            matches: items(&b["matches"]),
                            keys: &b["keys"],
                            analyses: &b["analyses"],
                        },
                    );
                }
            }
            if let Some(mut extra) = layer {
                if record.get("handwriting_erase").is_some() {
                    record["erase_attempt"] = record["handwriting_erase"].take();
                }
                record["handwriting_erase"] = extra.clone();
                extra["image"] = number;
                extra["original_text"] = raw.into();
                out.cleaned.push(extra);
            }
            record["status"] = if !items(&record["matches"]).is_empty() {
                "MATCHED"
            } else if truthy(&record["error"]) {
                "UNAVAILABLE"
            } else if record["search_degraded"] == true {
                "DEGRADED"
            } else {
                "NO_MATCH"
            }
            .into();
            Ok(())
        })();
        if let Err(e) = attempt {
            record["status"] = "UNAVAILABLE".into();
            record["error"] = e.into();
        }
        records.push(record);
    }
    if truthy(&st.values["keyword_search_enabled"]) {
        let key = format!("keyword_budget:{}", q["id"]);
        let revision = keyword_budget_revision(q, &numbers.into_iter().collect::<Vec<_>>());
        let old = crate::cursor::ledger::kv(db, &key)
            .map_err(|e| e.to_string())?
            .unwrap_or(Value::Null);
        let mut budget = KeywordBudget::restore(
            if old["revision"] == revision {
                &old
            } else {
                &Value::Null
            },
            Instant::now(),
            wall_now(),
        );
        let mut service = public::PrintedSources(bank.as_mut());
        let mut sources: Vec<Value> = records
            .iter()
            .flat_map(|r| {
                items(&r["candidates"])
                    .iter()
                    .chain(items(&r["bank_candidates"]))
                    .filter(|c| {
                        !text(c, "passage").is_empty()
                            && items(&r["matches"])
                                .iter()
                                .any(|m| m["candidate_id"] == c["hint_id"])
                    })
                    .map(|c| json!({"passage":c["passage"],"paper":c["hint_id"]}))
            })
            .collect();
        let links = candidate_links(items(&q["parts"]));
        let mut unresolved: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(i, r)| {
                items(&r["matches"]).is_empty()
                    && r["image_sha256"].is_string()
                    && !text(selection[*i], "text").is_empty()
            })
            .map(|(i, _)| i)
            .collect();
        let mut passes = Vec::new();
        if unresolved.len() > 1 {
            passes.push(true);
        }
        passes.push(cache_only);
        passes.push(true);
        let mut source_counts = vec![None; records.len()];
        for local in passes {
            unresolved.retain(|&i|{
                if source_counts[i]==Some((sources.len(),local)){return true}
                let r=&mut records[i];let photo=selection[i];let n=r["image"].as_i64().unwrap_or_default();
                let mut owners=tasks.iter().filter(|t|items(&t["images"]).is_empty() || items(&t["images"]).contains(&r["image"]));
                let Some(task)=owners.next()else{return false};
                if owners.next().is_some() || !items(&task["images"]).contains(&r["image"]) || !is_objective(text(task,"type")){return false}
                let raw=text(photo,"text");let second=text(&r["handwriting_erase"],"text");let hash=text(r,"image_sha256");let material=text(task,"material");
                let saved=|v:&Value|->Result<(),String>{
                    if cache_only{return Ok(())}
                    let mut v=v.clone();v["revision"]=revision.as_str().into();
                    db.execute("INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![key,v.to_string()]).map_err(|e|e.to_string())?;Ok(())
                };
                let hit=budget.with_image(n,||(Instant::now(),wall_now()),saved,|limit|{
                    let expired=Instant::now()>=limit;
                    let end=if expired{Instant::now()+Duration::from_secs(5)}else{limit};
                    let mut hit=lookup::lookup(&mut service,&st.home,mode,raw,second,hash,material,&links,end,&sources,local||expired);
                    if expired && hit["status"]!="MATCHED"{hit=json!({"status":"BUDGET_EXPIRED"});}
                    Ok(hit)
                }).unwrap_or_else(|e|json!({"status":"UNAVAILABLE","error":e}));
                source_counts[i]=Some((sources.len(),local));
                if hit["status"]=="MATCHED" {
                    let mats=items(&q["grading"]["images"]).iter().find(|g|g["message_id"]==photo["id"]).map(|g|items(&g["materials"])).unwrap_or(&[]);
                    let scoped=hit["source_only"]!=true && mats.len()<=1 && mats.first().is_none_or(|m|text(m,"type").is_empty()||m["type"]==task["type"]);
                    let mut hit=hit;
                    if scoped {out.references.push(json!({"source":hit["source"],"image":n,"text":hit["text"],"task_materials":[material],"keyword_verified":true,
                        "mapping":"与本张题图逐字吻合的原文片段，省略处不连续；答案以当前题的印刷依据为准。"}));}
                    else {hit["source_only"]=true.into();}
                    if !sources.contains(&hit){sources.push(hit.clone());}
                    r["keyword_search"]=hit;
                    return !scoped
                }
                if r["keyword_search"]["status"]!="MATCHED"{r["keyword_search"]=hit;}
                true
            });
        }
    }
    let hits = records.iter().filter(|r| r["status"] == "MATCHED").count();
    let unavailable = records
        .iter()
        .filter(|r| r["status"] == "UNAVAILABLE")
        .count();
    let mut note = format!("{} 张题图，{} 张确认原题", records.len(), hits);
    let partial = records
        .iter()
        .filter(|r| {
            items(&r["matches"]).is_empty()
                && items(&r["print_only"]).iter().any(|v| v["excerpt"] == true)
        })
        .count();
    if partial > 0 {
        note.push_str(&format!("，{partial} 张仅核对原文片段"));
    }
    if bank_unavailable {
        note.push_str("，本机原卷库不可用，保留本轮其他题面继续作答");
    }
    if unavailable > 0 {
        let login = records.iter().any(|r| r["error"] == provider::LOGIN_REQUIRED);
        note.push_str(&format!(
            "，{unavailable} 张搜题服务不可用{}，按原图继续",
            if login { "（上游要求登录，一小时内不再上传）" } else { "" }
        ));
    }
    let degraded = records.iter().filter(|r| r["status"] == "DEGRADED").count();
    if degraded > 0 {
        note.push_str(&format!(
            "，{degraded} 张搜题结果不可信（之前搜到过的原题复查也搜不到；已继续按原图核对）"
        ));
    }
    let erase_failures = records
        .iter()
        .filter(|r| {
            let receipt = r.get("erase_attempt").unwrap_or(&r["handwriting_erase"]);
            receipt["status"] == "FAILED"
                || receipt["status"] == "UNKNOWN" && truthy(&receipt["error"])
        })
        .count();
    if erase_failures > 0 {
        note.push_str(&format!(
            "，{erase_failures} 张去手写不可用，已按原图继续核对"
        ));
    }
    let status = if hits > 0 {
        "MATCHED"
    } else if !out.cleaned.is_empty() {
        "CLEANED"
    } else {
        "STUDENT_ONLY"
    };
    q["references"] = out.references.into();
    q["cleaned_images"] = out.cleaned.into();
    q["answer_keys"] = out.keys.into();
    Ok(Some(json!({"status":status,"note":note,"images":records})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_108_verified_syntax_never_requests_objective_search_or_erase() {
        let (q, mut plan) = crate::worker::marking::local_sentence::tests::example();
        assert!(wanted(&q, items(&plan["tasks"])).is_none());
        plan["tasks"][0]["type"] = "阅读理解".into();
        assert_eq!(wanted(&q, items(&plan["tasks"])), Some(BTreeSet::from([1])));
    }

    #[test]
    fn fs_vision_074_same_passage_different_choices_cannot_supply_an_answer_or_analysis() {
        use crate::worker::marking::local_choice::SHEET;
        let run = |raw: &str, source: &str, layout: bool| {
            let mut candidate = provider::projection::structure(source);
            candidate["text"] = source.into();
            candidate["hint_id"] = "synthetic".into();
            let (mut matches, _) = matching::confirm(raw, std::slice::from_ref(&candidate));
            assert_eq!(matches.len(), 1);
            matches[0]["layout_view"] = layout.into();
            let mut record = json!({"image":1,"matches":[],"candidates":[candidate],"matched_on":"去手写后重搜"});
            let mut evidence = Evidence::default();
            bind(
                &mut evidence,
                &mut record,
                &mut HashSet::new(),
                raw,
                Edition {
                    candidates: std::slice::from_ref(&candidate),
                    matches: &matches,
                    keys: &json!({"synthetic":"4. A"}),
                    analyses: &json!({"synthetic":"private review only"}),
                },
            );
            (record, evidence)
        };
        for layout in [false, true] {
            let variant = SHEET.replace("Do homework.", "Visit another town.");
            let (record, observed) = run(SHEET, &variant, layout);
            assert_eq!(record["print_only"][0]["option_conflict"], true);
            assert!(items(&record["matches"]).is_empty());
            assert!(keys::candidates_for(&record, None).is_empty());
            assert!(observed.keys.is_empty());
            let result = json!(observed.references).to_string();
            assert!(result.contains("village library"));
            assert!(!result.contains("Visit another town"));
            assert!(!result.contains("private review only"));
            let changed = SHEET.replace("A. Find space.", "E. Find space.");
            let (wrong, rejected) = run(&changed, SHEET, layout);
            assert_eq!(wrong["print_only"][0]["option_conflict"], true);
            assert!(rejected.keys.is_empty());
            assert!(items(&wrong["matches"]).is_empty());
            let target = json!({"images":[1],"material":"village library"});
            let other = json!({"images":[2],"material":"village library"});
            let q = json!({"references":rejected.references});
            assert_eq!(keys::task_references(&q, &target).len(), 1);
            assert!(keys::task_references(&q, &other).is_empty());
            let (exact, verified) = run(SHEET, SHEET, layout);
            assert_eq!(items(&exact["matches"]).len(), 1);
            assert_eq!(verified.keys[0]["student_key"]["4"], "A");
            assert!(
                !json!(verified.references)
                    .to_string()
                    .contains("private review only")
            );
        }
        let hidden = "This additional paragraph changes the conclusion of the story. All the books were lost and the children stopped reading immediately.";
        let source = SHEET.replace("Their teacher", &format!("{hidden} Their teacher"));
        let (record, observed) = run(SHEET, &source, false);
        assert_eq!(record["print_only"][0]["passage_gap"], true);
        assert!(observed.keys.is_empty());
        assert!(!json!(observed.references).to_string().contains("lost"));
        assert!(keys::candidates_for(&record, None).is_empty());
        let reordered = SHEET.replace(
            "A. Find space.\nB. Buy books.",
            "A. Buy books.\nB. Find space.",
        );
        let (_, verified) = run(&reordered, SHEET, false);
        assert_eq!(verified.keys[0]["student_key"]["4"], "B");
    }

    #[test]
    fn fs_vision_061_only_independent_complete_choice_replaces_erase() {
        use crate::worker::marking::local_choice::SHEET;
        let mut c = provider::projection::structure(SHEET);
        c["text"] = SHEET.into();
        c["hint_id"] = "synthetic".into();
        // Separated OCR errors prevent the ordinary consecutive-run match.
        let raw = SHEET
            .replace("welcomed", "welcamed")
            .replace("bring", "brlng")
            .replace("club at", "clab at");
        assert!(
            matching::confirm(&raw, std::slice::from_ref(&c))
                .0
                .is_empty()
        );
        let run = |raw: &str, items: &[Value], recovered: &str, fail: bool| {
            let mut record = json!({});
            let mut order = String::new();
            let result = read_joint(
                &mut record,
                &mut order,
                raw,
                items,
                |log, alternate| {
                    if !alternate {
                        log.push('O');
                        return Some(json!({"reader":"原图本地复读","text":"original fallback"}));
                    }
                    log.push('L');
                    (!recovered.is_empty())
                        .then(|| json!({"reader":"原图本地复读","text":recovered}))
                },
                |log| {
                    log.push('E');
                    if fail {
                        Err("offline".into())
                    } else {
                        Ok(json!({"status":"CLEANED","text":"synthetic erase"}))
                    }
                },
            );
            (order, record, result)
        };
        let candidates = std::slice::from_ref(&c);
        let (calls, receipt, layer) = run(&raw, candidates, SHEET, false);
        assert_eq!(calls, "L");
        assert_eq!(receipt["local_print_verified"], true);
        assert!(receipt["handwriting_erase"].is_null());
        assert_eq!(layer.unwrap()["text"], SHEET);
        assert_eq!(run(&raw, candidates, SHEET, false).0, "L");
        assert_eq!(run(&raw, &[], SHEET, false).0, "E");
        assert_eq!(run(&raw, &[c.clone(), c.clone()], SHEET, false).0, "E");
        for recovered in [
            String::new(),
            raw.clone(),
            SHEET.replace("C. ", "D. "),
            SHEET.replace("Share", "Not share"),
            SHEET.replace("Buy", "Sell"),
            SHEET.replace("4.", "5."),
        ] {
            let (calls, receipt, layer) = run(&raw, candidates, &recovered, false);
            assert_eq!(calls, "LE");
            assert!(receipt["local_print_verified"].is_null());
            assert_eq!(layer.unwrap()["status"], "CLEANED");
        }
        let (calls, receipt, layer) = run(&raw, candidates, "unmatched independent reread", true);
        assert_eq!(calls, "LEO");
        assert_eq!(receipt["handwriting_erase"]["status"], "FAILED");
        assert_eq!(layer.unwrap()["text"], "original fallback");
        assert_eq!(
            run(&raw.replace("Buy", "Sell"), candidates, SHEET, false).0,
            "E"
        );
        assert_eq!(
            run(
                &raw.replace("winter", "winter never"),
                candidates,
                SHEET,
                false
            )
            .0,
            "E"
        );
        for (path, value) in [
            ("/text_structure_complete", json!(false)),
            ("/questions/0/options/B", json!("A different choice.")),
            ("/questions/0/number", json!("7")),
            ("/questions/0/option_order", json!(["B", "A", "C", "D"])),
            ("/questions/0/stem", json!("Why is this not correct?")),
            ("/passage", json!("Part of the passage.")),
            (
                "/missing_fields",
                json!(["reference_image_content_unverified"]),
            ),
        ] {
            let mut changed = c.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert_eq!(run(&raw, &[changed], SHEET, false).0, "E", "{path}");
        }
    }

    #[test]
    fn fs_vision_056_partial_or_shadow_bank_matches_never_skip_print_verification() {
        let exact = json!({"matches":[{"verified_print":true,"exact_photo":true}]});
        for reader in ["joint", "local"] {
            assert!(full_print(reader, "supplement", &exact));
            for mode in ["off", "shadow"] {
                assert!(!full_print(reader, mode, &exact));
            }
            for m in [
                json!({"exact_photo":true}),
                json!({"verified_print":true}),
                json!({}),
            ] {
                assert!(!full_print(reader, "supplement", &json!({"matches":[m]})));
            }
        }
        assert!(!full_print("youdao", "supplement", &exact));
        assert!(!full_print("assisted", "supplement", &exact));
    }

    #[test]
    fn fs_vision_053_native_print_precedes_erase_and_honors_settings() {
        let local = json!({"reader":"本地印刷层"});
        assert_eq!(
            read_first(|| Some(local.clone()), || panic!("unneeded derivative")),
            Some(local.clone())
        );
        assert_eq!(read_first(|| None, || Some(json!(2))), Some(json!(2)));
        assert_eq!(read_first(|| None, || None), None);
        for reader in ["joint", "assisted", "youdao", "local"] {
            assert!(!erase::eligible(reader, &[], 0));
            assert!(!erase::eligible(reader, &[json!({})], 40));
            assert_eq!(erase::eligible(reader, &[json!({})], 39), reader == "joint");
        }
        let writing = json!({"type":"应用文","images":[1,2],"unit":{"prompt":[[1,"全图"]]}});
        assert!(wanted(&Value::Null, &[writing.clone()]).is_none());
        assert_eq!(
            wanted(
                &Value::Null,
                &[writing, json!({"type":"阅读理解","images":[3]})]
            ),
            Some(BTreeSet::from([3]))
        );
    }

    #[test]
    fn aa_037_degraded_health_keeps_live_search_available() {
        let service = json!({"status":"ok","protocolVersion":"14.53.0"});
        let degraded = crate::service::health::search_status(
            &service,
            &json!({"verdict":"degraded","checked_at":1000,"since":900}),
        );
        assert_eq!(degraded["ok"], false);
        assert!(allows_live_search(&degraded));
        let unknown = crate::service::health::search_status(
            &service,
            &json!({"verdict":"unknown","checked_at":1000,"reason":"ZYB_RATE_LIMIT_WAIT"}),
        );
        assert_eq!(unknown["ok"], false);
        assert!(allows_live_search(&unknown));
        let incompatible = crate::service::health::search_status(
            &json!({"status":"ok","protocolVersion":"wrong"}),
            &Value::Null,
        );
        assert!(!allows_live_search(&incompatible));
    }

    #[test]
    fn fs_infra_006_erase_failure_keeps_local_reread_and_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("image.response.json");
        let stage = dir.path().join("image.response.json.stage");
        std::fs::write(&output, b"last complete receipt").unwrap();
        std::fs::write(&stage, b"partial response").unwrap();
        answer_vision::clean_png::save_locked(&output, b"new response").unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"new response");
        // A fixed legacy stage might belong to a concurrent writer.
        // Preserve it byte for byte and leave no temporary file of our own.
        assert_eq!(std::fs::read(&stage).unwrap(), b"partial response");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        let mut record = json!({"candidates":[{"hint_id":"paper"}]});
        let local = json!({"reader":"原图本地复读","text":"the wording on the printed page"});
        assert_eq!(
            second_read(
                &mut record,
                None,
                Some(Err("temporary file unavailable".into())),
                || Some(local.clone())
            ),
            Some(local)
        );
        assert_eq!(record["handwriting_erase"]["status"], "FAILED");
        assert_eq!(record["candidates"][0]["hint_id"], "paper");
        let cached = json!({"status":"CLEANED","text":"already read"});
        assert_eq!(
            second_read(&mut record, Some(cached.clone()), None, || panic!(
                "cached image was reread"
            )),
            Some(cached.clone())
        );
        assert_eq!(
            second_read(&mut record, None, Some(Ok(cached.clone())), || panic!(
                "cleaned image was reread"
            )),
            Some(cached)
        );
    }
}
