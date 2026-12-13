use super::sequence::{self, Batch};
use super::*;
use crate::cursor::{cases::CaseRecorder, locator, record_cards, state};
use image::RgbImage;
use rusqlite::OptionalExtension;
pub(super) const GAP: &str = "补读未读数时两屏之间未能连上，保留读位并缩小步幅重试";
pub(super) const UNCONFIRMED: &str = "最新位置未确认，保留已读位置";
pub(super) const RELOCATING: &str = "正在重新定位已读消息";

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
    }
    put(db, &unconfirmed_key(g), &next)?;
    Err(Error::Viewport(reason.into()))
}
pub struct Older {
    pub rows: Vec<Bubble>,
    pub shift: Option<i32>,
    pub at: String,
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
    if previous != GAP {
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
            let connected = sequence::fresh_join(older.rows.clone(), &prior, &all, older.shift)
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
    let configured = r.st.values["read_cursor_mode"].as_str().unwrap_or("shadow");
    if configured == "active" && !r.bottom.confirmed {
        return Err(Error::Viewport("最新位置未确认，保留已读位置".into()));
    }
    // A transient old viewport must not turn a previously identified mixed
    // batch into an ordinary timeout. Its identity survives client restarts,
    // while only recent reads on a monotone timeline count toward the budget.
    let prior = ledger::kv(db, &unconfirmed_key(g))?.unwrap_or(Value::Null);
    let batch = &prior["mixed"];
    // Unread counts for an opened batch never shrink (see note_unread).
    // A smaller count or a new durable tail belongs to a different batch.
    let pending = configured == "shadow" && last > 0 && batch["last_id"] == last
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
    let reactions = h.reactions().filter(|_| configured == "shadow" && r.bottom.confirmed);
    let same_screen = screen_tail.is_some() && !r.signature.is_empty()
        && saved["signature"] == r.signature;
    if same_screen && !pending {
        if r.expected == 0 {
            return Ok((vec![], false));
        }
        // Legacy reads provide stable scroll evidence but never measure gap.
        // This matches a saved screen, without claiming a confirmed bottom.
        if (r.bottom.confirmed || configured == "legacy" && r.bottom.stable && !r.bottom.jump)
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
    let mode = if configured == "active" && r.previous != 0 && (truthy(saved) || !tail.is_empty()) {
        "shadow"
    } else {
        configured
    };
    let active = mode == "active";
    let ack = r.st.values["ack_text"].as_str().unwrap_or_default();
    let hours = r.st.values["resync_after_hours"]
        .as_f64()
        .unwrap_or_default();
    let initialized = truthy(&r.group_state["initialized"]);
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
    let evidence = active || r.bottom.confirmed || sequence::newer_label(r.latest, &tail, r.at);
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
    let limit = if active || fail == 0 || !evidence {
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
    let mut veto = false;
    let mut reported = false;
    let mut decision = Value::Null;
    let mut replay =
        vec![json!({"rows":state::observations(&sequence::records(&all),r.at,0),"overlap":0})];
    let mut anchor = None;
    macro_rules! record{($kind:expr,$outcome:expr,$done:expr)=>{if let Some(rec)=h.cases(){let skip=reader_data::first_boundary(&sequence::records(r.latest),&tail_all,r.st,r.at,&mut read_anchor::Changes::default());let fallback=all.len()as i64-r.latest.len()as i64+skip as i64-1;
 let detail=json!({"view":observations(&all,&times,r.at),"pages":replay,"saved":saved,"tail":tail,"state":state,"ledger":ledger,"decision":{"outcome":$outcome,"anchor":anchor,"pages":pages,"bottom":{"confirmed":r.bottom.confirmed,"stable":r.bottom.stable,"jump_button":r.bottom.jump,"gap_px":r.bottom.gap,"rounds":r.bottom.rounds},"stale_hours":hours,"ack_text":ack,"exhausted":$done,"observed_at":r.at,"fallback_boundary":fallback,"candidate":decision}});let _=rec.record(g,$kind,&detail);}}}
    if screen_tail.is_none() && !tail.iter().any(|m| m["side"] != "center") {
        if initialized && (truthy(saved) || !tail.is_empty()) {
            record!("first_read", "no_usable_tail", false)
        }
        return Ok((fresh(db, r, h, false, &[], None)?, true));
    }
    loop {
        if pages > 0 {
            let Some(page) = h.next()? else {
                pages -= 1;
                break;
            };
            activity(
                db,
                g,
                None,
                &format!("{g}：查找已读位置，第 {pages}/{limit} 屏"),
            )?;
            times.push(page.at.clone());
            let older = page.rows;
            if r.expected > 0 && !gap && sequence::counted(&unread_pool) < r.expected {
                if let Some(joined) =
                    sequence::fresh_join(older.clone(), &last_page, &unread_pool, page.shift)
                {
                    unread_pool = joined
                } else {
                    gap = true
                }
            }
            let prev_len = all.len();
            all = sequence::join(older.clone(), &all, page.shift);
            if all.len() == prev_len + older.len()
                && sequence::shared_slot(&older, &last_page, page.shift)
            {
                h.restore()?;
                return Err(Error::Viewport(GAP.into()));
            }
            if pages <= 15 {
                replay.push(json!({"rows":state::observations(&sequence::records(&older),&page.at,pages),"overlap":older.len()+prev_len-all.len()}))
            }
            last_page = older;
        }
        let visible = sequence::records(&all);
        let mut candidate_changes = read_anchor::Changes::default();
        if pages == 0 && screen_tail.is_some() && let Some(pair) = reactions {
            anchor = crate::cursor::navigation::reactions::anchor(pair, saved, &visible, r.at, r.expected);
        }
        if !active && anchor.is_none() {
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
        if anchor.is_none() && !initialized && !active {
            h.restore()?;
            return Ok((fresh(db, r, h, false, &[], None)?, true));
        }
        let old_first = !active
            && (date
                || anchor.is_none()
                    && pages == 0
                    && hours > 0.
                    && tail
                        .first()
                        .and_then(|v| ledger::event_timestamp(s(v, "seen_at")))
                        .is_some_and(|seen| r.epoch - seen > hours * 3600.));
        if mode != "legacy" && !reported && pages <= 15 {
            decision = locator::locate(
                &observations(&all, &times, r.at),
                &state,
                &ledger,
                ack,
                r.bottom.confirmed,
                r.at,
                hours,
            );
            let k = s(&decision, "kind");
            let boundary = decision["boundary"].as_u64().map(|i| i as usize);
            if active {
                anchor = boundary.filter(|&i| {
                    !same_screen || sequence::counted(&all[i + 1..]) >= r.expected
                });
                veto |= decision["vetoes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|v| matches!(s(v, "why"), "候选位于过早日期" | "边界之后出现更早的日期"));
                match k {
                    "stale" => {
                        record!("stale", "first_read_latest_view", false);
                        notice(
                            db,
                            g,
                            None,
                            r.at,
                            "INFO",
                            "已读位置超过重同步时限，按当前画面继续",
                        )?;
                        h.restore()?;
                        if gap {
                            return Err(Error::Viewport(GAP.into()));
                        }
                        let rows = fresh(
                            db,
                            r,
                            h,
                            true,
                            &[],
                            (pages > 0).then_some(if r.expected > 0 { unread_pool } else { all }),
                        )?;
                        if initialized && r.bottom.confirmed {
                            changes.confirmed_unread = sequence::unread_start(&rows, r.expected)
                                .map(|i| i..rows.len());
                        }
                        return Ok((rows, true));
                    }
                    "first_read" => break,
                    "abort" => {
                        return Err(Error::Viewport("最新位置未确认，保留已读位置".into()));
                    }
                    _ => (),
                }
            } else {
                let old_kind = if old_first {
                    "first_read"
                } else if anchor.is_some() {
                    "matched"
                } else {
                    "page_more"
                };
                let new_kind = if matches!(k, "first_read" | "stale") {
                    "first_read"
                } else if boundary.is_some() {
                    "matched"
                } else {
                    k
                };
                if old_kind != new_kind || new_kind == "matched" && anchor != boundary {
                    if cases::claim_shadow_report(db, g, r.epoch)? {
                        record!("shadow_disagrees", old_kind, false);
                        notice(
                            db,
                            g,
                            None,
                            r.at,
                            "INFO",
                            &format!("已读位置并跑分歧：原 {old_kind}，新 {k}，第 {pages} 屏"),
                        )?
                    }
                    reported = true
                }
            }
        }
        if old_first && !evidence && !overdue {
            h.restore()?;
            return unconfirmed(db, g, waiting, r.epoch, searched);
        }
        if old_first {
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
                } else if configured == "shadow"
                    && reader_data::needs_reply_boundary(
                        db, r.st, g, &sequence::records(&rows), &tail_all, start, r.at,
                    )?
                {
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
            return Ok((rows, true));
        }
        if let Some(i) = anchor {
            if pages > 0 || active {
                notice(
                    db,
                    g,
                    None,
                    r.at,
                    "INFO",
                    &format!(
                        "已读位置：{}，回查 {pages} 屏，其后 {} 条",
                        if active {
                            s(&decision, "kind")
                        } else {
                            "原序列"
                        },
                        all.len() - i - 1
                    ),
                )?
            }
            h.restore()?;
            changes.recalled.append(&mut candidate_changes.recalled);
            changes.reloaded.append(&mut candidate_changes.reloaded);
            return Ok((all.split_off(i + 1), false));
        }
        // Once the screen shows the newest stored time label with an earlier one above it, the
        // read position can only be in the pages already seen: stop instead of paging on.
        if pages >= limit || sequence::passed_read_position(&all, &tail, r.at) {
            break;
        }
        pages += 1;
    }
    h.restore()?;
    // A changed frame can lose the teacher's last bubble. Keep the prior
    // on-screen boundary through the exhaustion fallback as well.
    if !gap && !veto && r.bottom.confirmed && truthy(&saved["resynced"])
        && let (Some(screen), Some(last)) = (screen_tail, tail.first())
        && let Some(i) = read_anchor::restored_pair(
            &sequence::records(&all), screen, last, r.at, ack, |name| roles::is_staff(r.st,name),
        )
        && sequence::counted(&all[i+1..]) >= r.expected
    {
        return Ok((all.split_off(i+1),false));
    }
    if mode == "shadow" && !reported && fail < 2 && cases::claim_shadow_report(db, g, r.epoch)? {
        record!("shadow_disagrees", "retry", true);
        notice(
            db,
            g,
            None,
            r.at,
            "INFO",
            "已读位置并跑分歧：原算法稍后重试，新算法按首次读取继续",
        )?
    }
    // Without evidence a search that found nothing is one more unconfirmed read, whatever the
    // group's error count, and is not made again before the read is overdue.
    if !evidence && !overdue {
        record!("anchor_not_found", "retry", true);
        return unconfirmed(db, g, waiting, r.epoch, true);
    }
    if active || fail >= 2 || overdue {
        record!(
            if veto {
                "false_match"
            } else {
                "anchor_not_found"
            },
            "first_read_latest_view",
            true
        );
        notice(
            db,
            g,
            None,
            r.at,
            "WARN",
            &format!(
                "{}，按首次读取规则继续（回查 {pages} 屏）",
                if veto {
                    "已读位置候选日期倒退"
                } else {
                    "已读位置无法确认"
                }
            ),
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
