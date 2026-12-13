//! Compare real message sequences, delivery receipts and time labels to locate the read boundary.
use super::fingerprint::{
    ack_name_variant, ledger_covers, read_address_variant, read_sender_variant, same, string,
};
use super::ledger::event_timestamp;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static DATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(\d{4})年)?(\d{1,2})月(\d{1,2})日(\d{1,2})[:：](\d{2})$").unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(今天|昨天|前天|星期[一二三四五六日天])?(\d{1,2})[:：](\d{2})$").unwrap()
});

fn date_time(text: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    let full = text.replacen(' ', "T", 1);
    if let Ok(d) = DateTime::parse_from_rfc3339(&full) {
        return Some((d, true));
    }
    if let Ok(d) = DateTime::parse_from_str(&full, "%Y-%m-%dT%H:%M%:z") {
        return Some((d, true));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(&full, format) {
            return Some((
                FixedOffset::east_opt(0)?.from_local_datetime(&d).single()?,
                false,
            ));
        }
    }
    None
}

fn iso(dt: &DateTime<FixedOffset>, aware: bool, minutes: bool) -> String {
    let mut out = dt
        .format(if minutes {
            "%Y-%m-%dT%H:%M"
        } else {
            "%Y-%m-%dT%H:%M:%S"
        })
        .to_string();
    if aware {
        out.push_str(&dt.format("%:z").to_string());
    }
    out
}

fn clock(label: &str, observed: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    let (seen, aware) = date_time(observed)?;
    let text: String = label
        .chars()
        .filter(|c| !c.is_whitespace() && !('\u{1c}'..='\u{1f}').contains(c))
        .collect();
    if let Some(m) = DATED.captures(&text) {
        let month: u32 = m[2].parse().ok()?;
        let year = m.get(1).map_or_else(
            || Some(seen.year() - i32::from(month > seen.month())),
            |s| s.as_str().parse().ok(),
        )?;
        let date = NaiveDate::from_ymd_opt(year, month, m[3].parse().ok()?)?;
        return Some((
            seen.offset()
                .from_local_datetime(&date.and_hms_opt(
                    m[4].parse().ok()?,
                    m[5].parse().ok()?,
                    0,
                )?)
                .single()?,
            aware,
        ));
    }
    let m = RELATIVE.captures(&text)?;
    let day = m.get(1).map_or("", |v| v.as_str());
    let days: i64 = if let Some(name) = day.strip_prefix("星期") {
        let weekday = "一二三四五六日"
            .chars()
            .position(|c| c.to_string() == name.replace('天', "日"))? as i64;
        (i64::from(seen.weekday().num_days_from_monday()) - weekday).rem_euclid(7)
    } else {
        match day {
            "昨天" => 1,
            "前天" => 2,
            _ => 0,
        }
    };
    let d = (seen.date_naive() - Duration::days(days)).and_hms_opt(
        m[2].parse().ok()?,
        m[3].parse().ok()?,
        0,
    )?;
    let mut out = seen.offset().from_local_datetime(&d).single()?;
    if day.is_empty() && aware && out > seen + Duration::minutes(5) {
        out -= Duration::days(1);
    }
    Some((out, aware))
}

pub fn clock_time(label: &str, observed: &str) -> Option<String> {
    clock(label, observed).map(|(d, a)| iso(&d, a, false))
}

fn center_clock(o: &Value, now: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    if let Some(s) = o["clock"].as_str().filter(|s| !s.is_empty()) {
        date_time(s)
    } else {
        clock(string(o, "text"), now)
    }
}

pub fn annotate_clocks(view: &mut [Value], observed: &str) {
    let mut current = Value::Null;
    for row in view {
        if row["side"] == "center" {
            if let Some((dt, a)) = center_clock(row, observed) {
                current = iso(&dt, a, true).into();
                row["clock"] = current.clone();
            }
        } else if row["clock"].as_str().is_none_or(str::is_empty) {
            row["clock"] = current.clone();
        }
    }
}

fn candidate(boundary: i64, score: f64, signal: &str, detail: Value) -> Value {
    json!({"boundary":boundary,"score":score,"signal":signal,"detail":detail})
}

fn observations(state: &Value) -> &[Value] {
    state["observations"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub fn match_sequence(view: &[Value], state: &Value, ack: &str) -> Vec<Value> {
    let stored: Vec<_> = observations(state)
        .iter()
        .filter(|o| o["side"] != "center")
        .collect();
    let Some(last) = stored.last().copied() else {
        return Vec::new();
    };
    let current: Vec<_> = view
        .iter()
        .enumerate()
        .filter(|(_, o)| o["side"] != "center" && o["cut"] != true)
        .collect();
    let variant_at = |end: usize, pos: usize| {
        let (index, o) = current[end];
        let r = stored[pos];
        read_sender_variant(o, r)
            || end > 0
                && pos > 0
                // The sequence list omits clipped bubbles, but addressed
                // variants require the physically adjacent student bubble.
                && view[current[end - 1].0 + 1..index]
                    .iter()
                    .all(|m| m["side"] == "center")
                && !string(o, "clock").is_empty()
                && o["clock"] == r["clock"]
                && read_address_variant(o, r, current[end - 1].1, stored[pos - 1], ack)
    };
    let mut out = Vec::new();
    for (end, &(index, o)) in current.iter().enumerate() {
        if super::read_quote::conflict(o, last) {
            continue;
        }
        let ordinary = same(o, last, 0.8, 0.88);
        let variant = !ordinary && variant_at(end, stored.len() - 1);
        if variant
            && !string(o, "clock").is_empty()
            && !string(last, "clock").is_empty()
            && o["clock"] != last["clock"]
        {
            continue;
        }
        if !ordinary && !variant {
            if end == 0 || stored.len() < 2 {
                continue;
            }
            let prev = stored[stored.len() - 2];
            let ack_matches = o["side"] == "right"
                && last["side"] == "right"
                && o["kind"] == "text"
                && last["kind"] == "text"
                && !string(o, "clock").is_empty()
                && o["clock"] == last["clock"]
                && prev["side"] == "left"
                && prev["kind"] == "text"
                && string(prev, "fingerprint").chars().count() >= 15
                && !super::read_quote::conflict(current[end - 1].1, prev)
                && same(current[end - 1].1, prev, 0.8, 0.88)
                && ack_name_variant(
                    string(o, "fingerprint"),
                    string(last, "fingerprint"),
                    string(prev, "sender"),
                    ack,
                );
            if !ack_matches {
                continue;
            }
        }
        let mut run = 1;
        let mut used_variant = variant;
        let mut gap = false;
        while run <= end && run < stored.len() {
            let previous = end - run;
            let pos = stored.len() - 1 - run;
            if super::read_quote::conflict(current[previous].1, stored[pos]) {
                break;
            }
            let ordinary_pair = same(current[previous].1, stored[pos], 0.8, 0.88);
            if !ordinary_pair && !variant_at(previous, pos) {
                break;
            }
            gap |= view[current[previous].0 + 1..current[previous + 1].0]
                .iter()
                .any(|m| m["side"] != "center");
            if gap && (used_variant || !ordinary_pair) {
                break;
            }
            used_variant |= !ordinary_pair;
            run += 1;
        }
        let chars = string(o, "fingerprint").chars().count();
        let long_text = ordinary && o["kind"] == "text" && chars >= 15;
        if run < 2 && !long_text {
            continue;
        }
        let page = o["page"].as_i64().unwrap_or(0);
        let clock_match = !string(o, "clock").is_empty() && o["clock"] == last["clock"];
        let score = (0.57
            + 0.12 * run as f64
            + if long_text { 0.10 } else { 0.0 }
            + if long_text && chars >= 30 { 0.06 } else { 0.0 }
            + if clock_match { 0.08 } else { 0.0 })
        .min(0.92)
            - 0.02 * page as f64;
        out.push(candidate(
            index as i64,
            (score * 1000.0).round_ties_even() / 1000.0,
            "sequence",
            json!({"run":run,"page":page}),
        ));
    }
    out
}

fn ts(value: &Value) -> Option<f64> {
    value.as_str().and_then(event_timestamp)
}

pub fn match_ledger(view: &[Value], state: &Value, ledger: &[Value]) -> Vec<Value> {
    let Some(last) = observations(state)
        .iter()
        .rev()
        .find(|r| r["side"] != "center")
    else {
        return vec![];
    };
    if last["side"] != "right" || last["kind"] != "text" {
        return vec![];
    }
    let mut entries = ledger.iter().filter(|e| ledger_covers(last, e));
    let Some(entry) = entries.next() else {
        return vec![];
    };
    if entries.next().is_some()
        || (!state["last_ledger_id"].is_null() && entry["id"] != state["last_ledger_id"])
    {
        return vec![];
    }
    let sent = ts(&entry["at"]);
    let saved = ts(&state["saved_at"]);
    if let Some(t) = sent
        && (saved.is_some_and(|s| t > s)
            || ts(&state["boundary_time"])
                .or(saved)
                .is_some_and(|f| t < f - 86400.0))
    {
        return vec![];
    }
    let mut matching = view.iter().enumerate().filter(|(_, o)| {
        o["side"] == "right" && o["kind"] == "text" && o["cut"] != true && ledger_covers(o, entry)
    });
    let Some((i, _)) = matching.next() else {
        return vec![];
    };
    if matching.next().is_some() {
        vec![]
    } else {
        vec![candidate(
            i as i64,
            0.95,
            "ledger",
            json!({"ledger_id":entry["id"]}),
        )]
    }
}

pub fn match_clock(view: &[Value], state: &Value, now: &str) -> Vec<Value> {
    let Some(boundary) = ts(&state["boundary_time"]) else {
        return vec![];
    };
    let mut previous = None;
    for (index, o) in view
        .iter()
        .enumerate()
        .filter(|(_, o)| o["side"] == "center")
    {
        let Some((d, a)) = center_clock(o, now) else {
            continue;
        };
        let s = d.timestamp() as f64;
        if s > boundary {
            let details = match previous {
                Some(t) if t < boundary => json!({"minute":iso(&d,a,false)}),
                Some(t) if t == boundary => json!({"ambiguous_minute":true}),
                _ => return vec![],
            };
            return vec![candidate(index as i64 - 1, 0.6, "clock", details)];
        }
        previous = Some(s);
    }
    vec![]
}

fn veto(view: &[Value], c: &Value, state: &Value, now: &str) -> Option<String> {
    if c["detail"]["ambiguous_minute"] == true {
        return Some("ambiguous_minute".into());
    }
    let i = c["boundary"].as_i64()?;
    if let Some(floor) = ts(&state["boundary_time"])
        .or_else(|| ts(&state["saved_at"]))
        .map(|t| t - 2.0 * 86400.0)
    {
        if i >= 0 && ts(&view[i as usize]["clock"]).is_some_and(|t| t < floor) {
            return Some("候选位于过早日期".into());
        }
        if view[(i + 1) as usize..]
            .iter()
            .filter(|o| o["side"] == "center")
            .any(|o| center_clock(o, now).is_some_and(|(d, _)| (d.timestamp() as f64) < floor))
        {
            return Some("边界之后出现更早的日期".into());
        }
    }
    let page = c["detail"]["page"].as_i64().unwrap_or(0);
    if c["signal"] == "sequence" && page > 15 {
        return Some(format!("只有序列证据却在第 {page} 屏"));
    }
    None
}

pub fn locate(
    view: &[Value],
    state: &Value,
    ledger: &[Value],
    ack: &str,
    bottom: bool,
    now: &str,
    hours: f64,
) -> Value {
    let mut candidates = Vec::new();
    let mut vetoes = Vec::new();
    let decision = |kind: &str,
                    boundary: Value,
                    confidence: f64,
                    reason: String,
                    candidates: &[Value],
                    vetoes: &[Value]| {
        json!({
            "kind":kind,"boundary":boundary,"confidence":confidence,"reason":reason,"candidates":candidates,"vetoes":vetoes
        })
    };
    if !bottom {
        return decision(
            "abort",
            Value::Null,
            0.0,
            "视口未确认在最底部，本次不读".into(),
            &[],
            &[],
        );
    }
    candidates.extend(match_ledger(view, state, ledger));
    candidates.extend(match_sequence(view, state, ack));
    candidates.extend(match_clock(view, state, now));
    let mut kept = Vec::new();
    for c in &candidates {
        if let Some(why) = veto(view, c, state, now) {
            vetoes.push(json!({"signal":c["signal"],"boundary":c["boundary"],"why":why}));
        } else {
            kept.push(c);
        }
    }
    let score = |v: &Value| v["score"].as_f64().unwrap_or(0.0);
    kept.sort_by(|a, b| score(b).total_cmp(&score(a)));
    if let Some(&best) = kept.first() {
        if let Some(&rival) = kept
            .iter()
            .skip(1)
            .find(|r| r["boundary"] != best["boundary"] && score(best) - score(r) < 0.1)
        {
            vetoes.push(json!({"signal":best["signal"],"boundary":best["boundary"],
                "why":format!("与候选 {} 分数接近，含糊",rival["boundary"])}));
            kept.clear();
        } else if score(best) >= 0.8 {
            return decision(
                string(best, "signal"),
                best["boundary"].clone(),
                score(best),
                "高置信".into(),
                &candidates,
                &vetoes,
            );
        }
    }
    let stale = |v: &Value| {
        hours > 0.0
            && ts(v)
                .zip(event_timestamp(now))
                .is_some_and(|(s, n)| n - s > hours * 3600.0)
    };
    if stale(&state["saved_at"]) {
        return decision(
            "stale",
            Value::Null,
            0.0,
            format!("边界早于 {hours} 小时，按首次读取规则"),
            &candidates,
            &vetoes,
        );
    }
    if let Some(c) = kept.iter().find(|c| c["signal"] == "clock")
        && !state["boundary_time"].is_null()
        && !stale(&state["boundary_time"])
    {
        return decision(
            "clock",
            c["boundary"].clone(),
            score(c),
            "只有时间标签粗边界".into(),
            &candidates,
            &vetoes,
        );
    }
    let (kind, reason) = if view
        .iter()
        .map(|o| o["page"].as_i64().unwrap_or(0))
        .max()
        .unwrap_or(0)
        < 15
    {
        ("page_more", "证据不足，往上再翻一屏")
    } else {
        ("first_read", "翻页后仍无可靠边界，按首次读取规则")
    };
    decision(kind, Value::Null, 0.0, reason.into(), &candidates, &vetoes)
}
