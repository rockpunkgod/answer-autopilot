//! A stale resync can contain an assistant's complete answer to one student
//! and another student's unanswered upload. Preserve the original photo slots.
use super::*;
use crate::{
    cursor::fingerprint::norm_name,
    duty::{group_on, in_duty},
};
use chrono::{DateTime, Utc};
use std::ops::Range;

fn recipients(row: &Value, students: &BTreeMap<String, Vec<usize>>) -> Option<BTreeSet<String>> {
    let author = norm_name(s(&row["extra"]["quote"], "sender"));
    if !author.is_empty() {
        return Some(BTreeSet::from([author]));
    }
    roles::teacher_mentions(s(row, "text"), students.keys().map(String::as_str))
        .map(|names| names.into_iter().map(str::to_owned).collect())
}

pub(super) fn unanswered(
    db: &Connection,
    st: &Settings,
    g: &str,
    view: &[Value],
    confirmed: Range<usize>,
    end: usize,
    at: &str,
) -> Result<BTreeSet<usize>> {
    // The input can shrink when a cached original was independently recovered.
    // A changed batch cannot inherit offsets from the unfiltered one.
    if confirmed.end != view.len()
        || confirmed.start >= end
        || !DateTime::parse_from_rfc3339(at).is_ok_and(|time| in_duty(st, time.with_timezone(&Utc)))
    {
        return Ok(BTreeSet::new());
    }
    let enabled = db
        .query_row("SELECT enabled FROM groups WHERE name=?", [g], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?;
    if !group_on(st, &json!({"name":g,"enabled":enabled})) {
        return Ok(BTreeSet::new());
    }
    let mut pending = BTreeMap::<String, Vec<usize>>::new();
    let mut addressed = false;
    let mut acknowledged = None;
    for (i, row) in view.iter().enumerate().take(end).skip(confirmed.start) {
        if row["side"] == "right" {
            // Keep the original sent/unknown-operator boundary. Right-side receipts
            // are reconciled by the delivery ledger, never by this fallback.
            pending.clear();
            addressed = false;
            acknowledged = None;
            continue;
        }
        if row["side"] != "left" {
            // A single time divider is not a new speaker. A recall, notice,
            // or another divider breaks the link to the acknowledgement.
            acknowledged = match acknowledged.take() {
                Some((teacher, name, true))
                    if row["side"] == "center"
                        && crate::cursor::locator::clock_time(s(row, "text"), at).is_some() =>
                {
                    Some((teacher, name, false))
                }
                _ => None,
            };
            continue;
        }
        let sender = s(row, "sender");
        if roles::is_staff(st, sender) {
            let targets = recipients(row, &pending);
            let ack = roles::teacher_ack_text(st, s(row, "text"));
            // A named acknowledgement can be followed immediately by the
            // teacher's actual explanation without a second mention.
            if let Some((teacher, name, _)) = acknowledged.take()
                && targets.is_none()
                && sender == teacher
                && !ack
                && row["kind"] == "text"
                && roles::explanation(s(row, "text"))
            {
                pending.remove(&name);
            }
            let Some(targets) = targets else { continue };
            // Explicitly addressing a student outside the count still leaves
            // everyone pending inside the count unanswered.
            addressed = true;
            let single = targets.len() == 1;
            for name in targets {
                if ack {
                    if let Some(indices) = pending.get_mut(&name) {
                        indices.push(i);
                        if single {
                            acknowledged = Some((sender, name, true));
                        }
                    }
                } else {
                    pending.remove(&name);
                }
            }
        } else {
            acknowledged = None;
            if sender.trim().is_empty() || row["sender_cut"] == true {
                continue;
            }
            let name = norm_name(sender);
            if !name.is_empty() {
                pending.entry(name).or_default().push(i);
            }
        }
    }
    Ok(if addressed {
        pending.into_values().flatten().collect()
    } else {
        BTreeSet::new()
    })
}
