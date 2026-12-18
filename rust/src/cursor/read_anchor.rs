//! Legacy sequence-boundary evidence including exact-minute anchors, recalled posts and reloaded photos.
use super::{
    fingerprint::{
        ack_name_variant, name_similarity, norm_name, plain, read_address_variant,
        read_own_lines_alone, read_own_lines_variant, read_sender_variant, text_key,
    },
    ledger::event_timestamp_value,
    read_quote, receipts,
};
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Timelike};
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn clean(v: &Value) -> bool {
    v["sender_cut"] != true && !s(v, "sender").is_empty()
}
fn same(a: &Value, b: &Value) -> bool {
    receipts::same(a, b) && !read_quote::conflict(a, b)
}
fn old(m: &Value) -> Vec<&Value> {
    m["extra"]["previous_observations"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_else(|| vec![m])
}
type Clock = (NaiveDate, u32, u32);
pub fn minute(label: &str, observed: &str) -> Option<(NaiveDate, u32, u32)> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(今天|昨天|前天|星期[一二三四五六日天])?(\d{1,2}):(\d{2})$").unwrap()
    });
    let t = label
        .split_whitespace()
        .collect::<String>()
        .replace('：', ":");
    let m = RE.captures(&t)?;
    let hour = m[2].parse().ok()?;
    let min = m[3].parse().ok()?;
    if hour >= 24 || min >= 60 {
        return None;
    }
    let mut date = NaiveDate::parse_from_str(observed.get(..10)?, "%Y-%m-%d").ok()?;
    let weekday = date.weekday().num_days_from_monday() as i64;
    let day = m.get(1).map(|m| m.as_str()).unwrap_or_default();
    let back = match day {
        "昨天" => 1,
        "前天" => 2,
        s if s.starts_with("星期") => {
            let index = "一二三四五六日"
                .chars()
                .position(|ch| Some(ch) == s.replace('天', "日").chars().last())?
                as i64;
            (weekday - index).rem_euclid(7)
        }
        _ => 0,
    };
    date -= TimeDelta::days(back);
    Some((date, hour, min))
}
fn clocks(rows: &[&Value], at: Option<&str>) -> Vec<Option<Clock>> {
    let mut stamp = None;
    rows.iter()
        .map(|v| {
            if v["side"] == "center" {
                stamp = minute(s(v, "text"), at.unwrap_or_else(|| s(v, "seen_at")));
                None
            } else {
                stamp.take()
            }
        })
        .collect()
}
pub fn recall(text: &str) -> Option<(bool, String)> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:来自微信的)?(.+?)撤回了一条消息").unwrap());
    if text.contains("无法撤回") {
        return None;
    }
    let m = RE.captures(text.trim())?;
    let name = m[1].trim();
    Some((
        name == "你",
        if name == "你" {
            String::new()
        } else {
            norm_name(name)
        },
    ))
}
fn recall_notice(row: &Value) -> Option<(bool, String)> {
    (row["side"] == "center")
        .then(|| recall(s(row, "text")))
        .flatten()
}
fn recalled_sender(row: &Value, notice: &(bool, String)) -> bool {
    if notice.0 {
        row["side"] == "right"
    } else {
        row["side"] == "left" && name_similarity(&norm_name(s(row, "sender")), &notice.1) >= 0.8
    }
}

/// Walk outwards from the surviving anchor. Each missing bubble must be replaced by its own
/// notice, in order. Notices already present in history occupy their original slots too.
fn recall_slots_match(
    history: &[&Value],
    view: &[&Value],
    old_anchor: usize,
    new_anchor: usize,
    dropped: &[usize],
) -> bool {
    let significant = |row: &&Value| row["side"] != "center" || recall_notice(row).is_some();
    let matches = |index: usize, current: &Value| {
        let stored = history[index];
        if dropped.contains(&index) {
            recall_notice(current).is_some_and(|notice| recalled_sender(stored, &notice))
        } else if stored["side"] == "center" {
            recall_notice(stored) == recall_notice(current)
        } else {
            same(current, stored)
        }
    };
    let mut before = view[..new_anchor].iter().copied().rev().filter(significant);
    if dropped[0] < old_anchor {
        // Include old notices immediately before the first substitution: a cropped view with
        // just one of two identical notices cannot establish which occurrence survived.
        let start = history[..dropped[0]]
            .iter()
            .rposition(|r| r["side"] != "center")
            .map_or(0, |i| i + 1);
        for i in (start..old_anchor)
            .rev()
            .filter(|&i| significant(&history[i]))
        {
            if !before.next().is_some_and(|row| matches(i, row)) {
                return false;
            }
        }
    }
    let mut after = view[new_anchor + 1..].iter().copied().filter(significant);
    (old_anchor + 1..history.len())
        .filter(|&i| significant(&history[i]))
        .all(|i| after.next().is_some_and(|row| matches(i, row)))
}
type Score = (bool, usize, bool);
type Candidate = (Score, std::cmp::Reverse<usize>, usize);
// A client a few minutes ahead can render tomorrow's weekday before the
// local clock rolls over. Keep minute() and delivery time evidence strict.
fn midnight_label(old: &Value, new: &Value, before: Clock, after: Clock, at: &str) -> bool {
    if old["cut"] == true
        || new["cut"] == true
        || before.1 != 0
        || after.1 != 0
        || before.2 != after.2
        || after.0.signed_duration_since(before.0) != TimeDelta::days(7)
        || !s(old, "text").trim_start().starts_with("星期")
        || !s(new, "text")
            .trim_start()
            .starts_with(|c: char| c.is_ascii_digit())
    {
        return false;
    }
    let (Ok(seen), Ok(now)) = (
        DateTime::parse_from_rfc3339(s(old, "seen_at")),
        DateTime::parse_from_rfc3339(at),
    ) else {
        return false;
    };
    seen.date_naive().succ_opt() == Some(after.0)
        && now.date_naive() == after.0
        && now.hour() == 0
        && 24 * 60 + after.2 <= seen.hour() * 60 + seen.minute() + 10
}

struct Search<'a> {
    view: &'a [&'a Value],
    history: &'a [&'a Value],
    at: &'a str,
    current: Vec<(usize, &'a Value)>,
    stamps: Vec<Option<Clock>>,
    stored_clocks: Vec<Option<Clock>>,
    ack: &'a str,
    allow_single: bool,
    contextual_only: bool,
}
impl Search<'_> {
    fn midnight_pair(
        &self,
        end: usize,
        stored: &[(usize, &Value)],
        before: Clock,
        after: Clock,
    ) -> bool {
        let [.., (prev, a), (last, b)] = stored else {
            return false;
        };
        let (index, y) = self.current[end];
        if end == 0
            || *last != prev + 2
            || index != self.current[end - 1].0 + 2
            || !midnight_label(
                self.history[last - 1],
                self.view[index - 1],
                before,
                after,
                self.at,
            )
        {
            return false;
        }
        let (prior, x) = self.current[end - 1];
        let exact = |r: &Value, m: &Value| {
            r["cut"] != true
                && m["cut"] != true
                && r["side"] == m["side"]
                && r["kind"] == m["kind"]
                && !s(r, "fingerprint").is_empty()
                && r["fingerprint"] == m["fingerprint"]
                && !read_quote::conflict(m, r)
                && (m["side"] == "right" || clean(m) && clean(r) && m["sender"] == r["sender"])
        };
        if !exact(a, x)
            || !exact(b, y)
            || a["side"] == b["side"] && a["fingerprint"] == b["fingerprint"]
        {
            return false;
        }
        // An earlier clock, if visible in both copies, must agree too.
        let previous = |stamps: &[Option<Clock>], i: usize| {
            (0..=i).rev().find_map(|p| stamps[p].map(|t| (p, t)))
        };
        match (
            previous(&self.stored_clocks, *prev),
            previous(&self.stamps, prior),
        ) {
            (Some((j, old)), Some((i, new))) => {
                new <= after
                    && (old == new
                        || midnight_label(self.history[j - 1], self.view[i - 1], old, new, self.at))
            }
            (None, Some((_, new))) => new <= after,
            (Some((_, old)), None) => old.0 < after.0 && (old.0 != before.0 || old <= before),
            (None, None) => true,
        }
    }

    fn variant_at(&self, end: usize, stored: &[(usize, &Value)], pos: usize) -> bool {
        let (index, m) = self.current[end];
        let (j, r) = stored[pos];
        if read_quote::conflict(m, r) {
            return false;
        }
        read_sender_variant(m, r)
            || read_own_lines_variant(m, r)
            || end > 0
                && pos > 0
                && self.stamps[index].is_some()
                && self.stamps[index] == self.stored_clocks[j]
                && read_address_variant(m, r, self.current[end - 1].1, stored[pos - 1].1, self.ack)
    }

    fn same_at(&self, end: usize, stored: &[(usize, &Value)], pos: usize) -> bool {
        same(self.current[end].1, stored[pos].1) || self.variant_at(end, stored, pos)
    }

    fn find(&self, stored: &[(usize, &Value)], original: bool) -> Option<Candidate> {
        let &(j, last) = stored.last()?;
        let last_clock = self.stored_clocks[j];
        let mut best = None;
        for (end, &(index, m)) in self.current.iter().enumerate() {
            let clock = self.stamps[index];
            let midnight = match (last_clock, clock) {
                (Some(old), Some(new)) if old != new => {
                    if !original || !self.midnight_pair(end, stored, old, new) {
                        continue;
                    }
                    true
                }
                _ => false,
            };
            let ordinary = same(m, last);
            if !ordinary && !self.variant_at(end, stored, stored.len() - 1) {
                let preceding = stored.len().checked_sub(2).map(|k| stored[k].1);
                if !(m["side"] == "right"
                    && last["side"] == "right"
                    && m["kind"] == "text"
                    && last["kind"] == "text"
                    && clock.is_some()
                    && clock == last_clock
                    && end > 0
                    && preceding.is_some_and(|p| {
                        p["side"] == "left"
                            && p["kind"] == "text"
                            && s(p, "fingerprint").chars().count() >= 15
                            && same(self.current[end - 1].1, p)
                            && ack_name_variant(
                                s(m, "fingerprint"),
                                s(last, "fingerprint"),
                                s(p, "sender"),
                                self.ack,
                            )
                    }))
                {
                    continue;
                }
            }
            let timed = midnight
                || last_clock.is_some()
                    && clock == last_clock
                    && plain(s(m, "fingerprint")) == plain(s(last, "fingerprint"))
                    && (m["side"] == "right"
                        || clean(m) && norm_name(s(m, "sender")) == norm_name(s(last, "sender")));
            let mut run = 1;
            while run <= end
                && run < stored.len()
                && self.same_at(end - run, stored, stored.len() - run - 1)
            {
                run += 1
            }
            if run <= end
                && run < stored.len()
                && self.current[end - run].1["extra"]
                    .get("previous_observations")
                    .is_some()
            {
                for before in self.current[..=end - run]
                    .iter()
                    .rev()
                    .flat_map(|(_, m)| old(m).into_iter().rev())
                {
                    if run == stored.len()
                        || !(same(before, stored[stored.len() - run - 1].1)
                            || read_sender_variant(before, stored[stored.len() - run - 1].1)
                                && !read_quote::conflict(before, stored[stored.len() - run - 1].1))
                    {
                        break;
                    }
                    run += 1;
                }
            }
            let streak = &stored[stored.len() - run..];
            let text = streak.iter().any(|(_, r)| r["kind"] == "text");
            // A new nickname variant is evidence for a sequence, not a
            // standalone anchor. Keep the existing single-row evidence rules.
            // A long bubble of ours whose readable lines agree is as strong as
            // a long exact text, provided no other stored bubble agrees too.
            let lines = !ordinary && read_own_lines_alone(m, last);
            let long = (ordinary || lines)
                && m["kind"] == "text"
                && s(m, "fingerprint").chars().count() >= 15
                && stored
                    .iter()
                    .filter(|(_, r)| same(m, r) || lines && read_own_lines_variant(m, r))
                    .take(2)
                    .count()
                    == 1;
            let first = ordinary
                && self.allow_single
                && stored.len() == 1
                && end == 0
                && m["fingerprint"] == last["fingerprint"];
            let sequence = run >= 2
                && (!self.contextual_only
                    || streak
                        .iter()
                        .map(|(_, v)| (s(v, "side"), s(v, "fingerprint")))
                        .collect::<BTreeSet<_>>()
                        .len()
                        >= 2);
            if timed || sequence || !self.contextual_only && (long || first) {
                best = best.max(Some(((timed, run, text), std::cmp::Reverse(end), index)));
            }
        }
        best
    }
}
/// How a read's look for messages a badge had counted ended (`schedule::owed_key`).
#[derive(Debug, PartialEq)]
pub(crate) enum Owed {
    /// The read position was found: everything after it is in this read.
    Found,
    /// Not found after this many screens; the read went on from the latest view.
    Missing(usize),
    /// Three searches started and none could be finished.
    Abandoned,
}
#[derive(Default)]
pub struct Changes {
    // Set once the look for owed messages is over, for the note to be closed when this read is stored.
    pub(crate) owed: Option<Owed>,
    pub recalled: Vec<i64>,
    pub reloaded: Vec<(i64, String)>,
    // Exact, counted suffix of a completed stale read. Never persisted or reused.
    pub(crate) confirmed_unread: Option<std::ops::Range<usize>>,
    // An earlier unconfirmed read independently established this exact prefix.
    pub(crate) resumed_mixed: bool,
    // The saved screen tail has no database IDs. A positional recall there must be
    // corroborated against the durable tail before it can change a ticket.
    recall_without_id: bool,
}
fn sequence(
    view: &[&Value],
    tail: &[Value],
    at: &str,
    ack: &str,
    single: bool,
    context: bool,
    changes: &mut Changes,
) -> Option<(Score, usize)> {
    let history = tail.iter().rev().collect::<Vec<_>>();
    let stored = history
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, v)| v["side"] != "center")
        .collect::<Vec<_>>();
    if stored.is_empty() {
        return None;
    }
    let q = Search {
        view,
        history: &history,
        at,
        current: view
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, v)| v["side"] != "center")
            .collect(),
        stamps: clocks(view, Some(at)),
        stored_clocks: clocks(&history, None),
        ack,
        allow_single: single,
        contextual_only: context,
    };
    let mut hit = q.find(&stored, true);
    if hit.is_none() {
        let mut collapsed = vec![];
        for &(i, v) in &stored {
            if collapsed.last().is_some_and(|(_, last): &(usize, &Value)| {
                ["kind", "side", "sender", "fingerprint"]
                    .iter()
                    .all(|&k| last.get(k) == v.get(k))
                    && !read_quote::conflict(last, v)
            }) {
                continue;
            }
            collapsed.push((i, v));
        }
        if collapsed.len() != stored.len() {
            hit = q.find(&collapsed, false);
        }
    }
    if hit.is_none() {
        let notices = view
            .iter()
            .filter_map(|m| recall_notice(m))
            .collect::<Vec<_>>();
        let opts = stored
            .iter()
            .enumerate()
            .skip(stored.len().saturating_sub(12))
            .filter(|(_, (_, r))| notices.iter().any(|n| recalled_sender(r, n)))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        'drop: for count in 1..=notices.len().min(3) {
            for mask in (1usize..1usize << opts.len())
                .rev()
                .filter(|m| m.count_ones() == count as u32)
            {
                let dropped = opts
                    .iter()
                    .enumerate()
                    .filter(|(b, _)| mask & (1 << b) != 0)
                    .map(|(_, i)| *i)
                    .collect::<Vec<_>>();
                let rest = stored
                    .iter()
                    .enumerate()
                    .filter_map(|(i, v)| (!dropped.contains(&i)).then_some(*v))
                    .collect::<Vec<_>>();
                if let Some(found) = q.find(&rest, false) {
                    let slots: Vec<_> = dropped.iter().map(|&i| stored[i].0).collect();
                    if !recall_slots_match(&history, view, rest.last()?.0, found.2, &slots) {
                        continue;
                    }
                    for i in dropped {
                        if let Some(id) = stored[i].1["id"].as_i64() {
                            changes.recalled.push(id);
                        } else {
                            changes.recall_without_id = true;
                        }
                    }
                    hit = Some(found);
                    break 'drop;
                }
            }
        }
    }
    let mut reload = &stored[..0];
    if hit.is_none() {
        for n in 1..=3 {
            if stored.len() <= n
                || stored[stored.len() - n..]
                    .iter()
                    .any(|(_, v)| v["kind"] != "image")
            {
                break;
            }
            if let Some(found) = q.find(&stored[..stored.len() - n], false) {
                hit = Some(found);
                reload = &stored[stored.len() - n..];
                break;
            }
        }
    }
    let (score, _, mut anchor) = hit?;
    if !reload.is_empty() {
        let following = view
            .iter()
            .enumerate()
            .skip(anchor + 1)
            .filter(|(_, v)| v["side"] != "center")
            .take(reload.len())
            .collect::<Vec<_>>();
        if following.len() != reload.len()
            || !following.iter().zip(reload).all(|((_, m), (_, r))| {
                m["kind"] == "image"
                    && m["side"] == r["side"]
                    && (r["side"] == "right"
                        || norm_name(s(m, "sender")) == norm_name(s(r, "sender"))
                        || s(r, "sender").is_empty()
                            && super::fingerprint::is_blank_sender(s(m, "sender")))
            })
        {
            return None;
        }
        changes.reloaded.extend(
            following.iter().zip(reload).filter_map(|((_, m), (_, r))| {
                Some((r["id"].as_i64()?, s(m, "fingerprint").into()))
            }),
        );
        anchor = following.last()?.0;
    }
    let trailing = tail
        .iter()
        .take_while(|r| r["side"] == "center")
        .collect::<Vec<_>>();
    for r in trailing.iter().rev() {
        if anchor + 1 < view.len() && same(view[anchor + 1], r) {
            anchor += 1;
        }
    }
    Some((score, anchor))
}
// Use the final sender after scroll overlap verification. A real short name
// already in view takes precedence over a later card with the same v6 key.
fn old_text_observation(m: &Value, earlier: &[Value], tail: &[Value]) -> Option<Value> {
    let key = m["extra"]["previous_text_fingerprint"].as_str()?;
    if m["cut"] == true
        || m["extra"].get("previous_observations").is_some()
        || m["side"] == "left" && !clean(m)
    {
        return None;
    }
    let sender_matches = |row: &Value| {
        row["cut"] != true
            && row["side"] == m["side"]
            && (m["side"] == "right"
                || clean(row) && norm_name(s(row, "sender")) == norm_name(s(m, "sender")))
    };
    let matches =
        |row: &Value| row["kind"] == "text" && row["fingerprint"] == key && sender_matches(row);
    if !tail.iter().any(matches) {
        return None;
    }
    // v6 could have read both the short and the compound file. Only use
    // another occurrence if the saved run actually contains that many.
    let previous = |row: &Value| {
        matches(row) || row["extra"]["previous_text_fingerprint"] == key && sender_matches(row)
    };
    let preceding = earlier.iter().filter(|row| previous(row)).count();
    let bubble = |r: &&Value| r["side"] != "center";
    if preceding > 0
        && (earlier
            .iter()
            .rev()
            .filter(bubble)
            .take_while(|row| previous(row))
            .count()
            != preceding
            || tail
                .iter()
                .filter(bubble)
                .take_while(|row| matches(row))
                .count()
                <= preceding)
    {
        return None;
    }
    let mut old = m.clone();
    old["kind"] = "text".into();
    old["fingerprint"] = key.into();
    Some(old)
}

pub fn anchor(
    view: &[Value],
    tail: &[Value],
    at: &str,
    ack: &str,
    single: bool,
    context: bool,
    changes: &mut Changes,
) -> Option<usize> {
    // Resolve v5 spellings against this saved tail only. The frame carries the
    // digest of the former OCR reading, never another plaintext sender alias.
    let mut migrated;
    let view = if view.iter().any(|m| {
        m["extra"]["previous_observations"][0]["sender_key"].is_string()
            || m["extra"]["previous_text_fingerprint"].is_string()
    }) {
        let names: std::collections::BTreeMap<_, _> = tail
            .iter()
            .filter(|r| r["side"] == "left")
            .map(|r| s(r, "sender"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|name| (super::fingerprint::visual_sender(name.as_bytes()), name))
            .collect();
        migrated = view.to_vec();
        for (i, m) in migrated.iter_mut().enumerate() {
            if let Some(old) = old_text_observation(m, &view[..i], tail) {
                m["extra"]["previous_observations"] = Value::Array(vec![old]);
            }
            if let Some(key) = m["extra"]["previous_observations"][0]["sender_key"].as_str()
                && let Some(name) = names.get(key)
            {
                m["extra"]["previous_observations"][0]["sender"] = Value::from(*name);
            }
        }
        &migrated
    } else {
        view
    };
    let visible = view.iter().collect::<Vec<_>>();
    let mut selected_changes = Changes::default();
    let mut best = sequence(
        &visible,
        tail,
        at,
        ack,
        single,
        context,
        &mut selected_changes,
    );
    for field in ["previous_observations", "previous_upright_observations"] {
        if !view.iter().any(|v| v["extra"].get(field).is_some()) {
            continue;
        }
        let mut owners = vec![];
        let mut old_view = vec![];
        for (i, m) in view.iter().enumerate() {
            let prior = m["extra"][field]
                .as_array()
                .map(|v| v.iter().collect())
                .unwrap_or_else(|| old(m));
            for v in prior {
                owners.push(i);
                old_view.push(v);
            }
        }
        let mut candidate_changes = Changes::default();
        if let Some((score, idx)) = sequence(
            &old_view,
            tail,
            at,
            ack,
            single,
            context,
            &mut candidate_changes,
        ) {
            let mapped = owners[idx];
            if best.is_none_or(|(c, j)| score > c || score == c && mapped < j) {
                best = Some((score, mapped));
                selected_changes = candidate_changes;
            }
        }
    }
    changes.recalled.extend(selected_changes.recalled);
    changes.reloaded.extend(selected_changes.reloaded);
    changes.recall_without_id |= selected_changes.recall_without_id;
    best.map(|(_, i)| i)
}

/// Our own bubbles stored from a screen that cut them (the end of a paragraph cut at the top,
/// or its start cut at the bottom, give or take four stray characters of the line cut through)
/// are compared by the text we actually sent, when exactly one recent answer paragraph starts
/// or ends with what was stored. A whole message of ours, or
/// nearly all of one, is compared as stored. Only the copy used for matching changes; the
/// stored rows stay as they are.
pub fn with_sent_text(rows: &[Value], sent: &[Value]) -> Vec<Value> {
    let keys = sent
        .iter()
        .map(|e| (e, plain(&text_key(s(e, "text")))))
        .collect::<Vec<_>>();
    rows.iter()
        .map(|r| {
            let part = plain(s(r, "fingerprint"));
            let n = part.chars().count();
            // An answer sent later can neither explain a fragment seen
            // earlier nor establish that it was a complete short message.
            let eligible = |entry: &Value| {
                !matches!((event_timestamp_value(&entry["at"]), event_timestamp_value(&r["seen_at"])),
                    (Some(when), Some(seen)) if when > seen)
            };
            if r["side"] != "right"
                || r["kind"] != "text"
                || n < 6
                || keys
                    .iter()
                    .any(|(e, k)| k.contains(&part) && n * 100 >= k.chars().count() * 92 && eligible(e))
            {
                return r.clone();
            }
            // A line cut through at the edge of the screen leaves a few stray characters.
            let parts = part
                .char_indices()
                .map(|(i, _)| i)
                .zip(std::iter::once(part.len()).chain(part.char_indices().rev().map(|(i, _)| i)))
                .take((n - 5).min(5))
                .map(|(start, end)| (&part[start..], &part[..end]))
                .collect::<Vec<_>>();
            let owns = |entry: &Value, k: &str| {
                if !parts
                    .iter()
                    .any(|(suffix, prefix)| k.ends_with(suffix) || k.starts_with(prefix))
                {
                    return false;
                }
                if !eligible(entry) {
                    return false;
                }
                // The address alone is shared by the acknowledgement and
                // every first paragraph to this student.
                let address = s(entry, "text")
                    .trim_start()
                    .strip_prefix(['＠', '@'])
                    .and_then(|t| t.split_whitespace().next())
                    .map(|name| text_key(name).len())
                    .unwrap_or_default();
                parts.iter().any(|(suffix, prefix)| {
                    k.ends_with(suffix) || prefix.len() > address && k.starts_with(prefix)
                })
            };
            let mut owners = keys
                .iter()
                .filter(|(e, k)| e["kind"] == "answer" && owns(e, k));
            match (owners.next(), owners.next()) {
                (Some((entry, _)), None) => {
                    let mut copy = r.clone();
                    copy["fingerprint"] = text_key(s(entry, "text")).into();
                    copy["text"] = entry["text"].clone();
                    copy
                }
                _ => r.clone(),
            }
        })
        .collect()
}
/// After selective resync the last stored student can appear on either side
/// of an already answered classmate before the teacher replies. When a repaint
/// loses the staff suffix, neither the database row alone nor an isolated
/// student is enough. Require both consecutive observations and their owners.
pub(super) fn restored_pair(
    view: &[Value],
    screen: &[Value],
    newest: &Value,
    at: &str,
    ack: &str,
    staff: impl Fn(&str) -> bool,
) -> Option<usize> {
    let pos = screen
        .iter()
        .position(|m| m["side"] != "center" && !staff(s(m, "sender")))?;
    if pos == 0
        || !screen[..pos]
            .iter()
            .any(|m| m["side"] == "left" && staff(s(m, "sender")))
    {
        return None;
    }
    let last_student = &screen[pos];
    let exact = |a: &Value, b: &Value| {
        a["side"] == "left"
            && b["side"] == "left"
            && clean(a)
            && clean(b)
            && a["kind"] == b["kind"]
            && !s(a, "fingerprint").is_empty()
            && a["fingerprint"] == b["fingerprint"]
            && !read_quote::conflict(a, b)
            && a["sender"] == b["sender"]
    };
    // Bind the recovered database row to this exact capture, then require
    // the entire run up to the last student, including a different sender.
    let mut owner = false;
    let mut other = false;
    let mut count = 0;
    for m in &screen[pos..] {
        if m["side"] != "left" || !clean(m) || staff(s(m, "sender")) {
            break;
        }
        owner |= exact(m, newest) && m["seen_at"] == newest["seen_at"];
        other |= m["sender"] != last_student["sender"];
        count += 1;
        if owner && other {
            break;
        }
    }
    if !owner || !other {
        return None;
    }
    let i = anchor(
        view,
        &screen[pos..],
        at,
        ack,
        false,
        false,
        &mut Changes::default(),
    )?;
    if i + 1 < count
        || !view[..=i]
            .iter()
            .rev()
            .zip(&screen[pos..pos + count])
            .all(|(a, b)| exact(a, b))
    {
        return None;
    }
    // A cropped reply can preserve some of the old paragraphs. Do not
    // present those paragraphs to teacher takeover a second time.
    let kept = view[i + 1..]
        .iter()
        .zip(screen[..pos].iter().rev())
        .take_while(|(a, b)| exact(a, b) && staff(s(b, "sender")))
        .count();
    Some(i + kept)
}

pub fn history_anchor(
    view: &[Value],
    screen: Option<&[Value]>,
    tail: &[Value],
    at: &str,
    ack: &str,
    resynced: bool,
) -> (Option<usize>, Changes) {
    let mut changes = Changes::default();
    if let Some(screen) = screen {
        if let Some(index) = anchor(view, screen, at, ack, false, true, &mut changes) {
            if changes.recall_without_id {
                let mut durable = Changes::default();
                if anchor(view, tail, at, ack, true, false, &mut durable) == Some(index) {
                    changes.recalled = durable.recalled;
                }
            }
            return (Some(index), changes);
        }
        if resynced {
            return (None, changes);
        }
    }
    let index = anchor(view, tail, at, ack, true, false, &mut changes);
    (index, changes)
}
