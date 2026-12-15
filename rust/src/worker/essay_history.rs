//! Look up only this student's own prompts, manuscripts and already delivered feedback.
use super::{WorkResult, items, s, writing};
use crate::{
    config::truthy,
    cursor::writing_followup::{delivered_essay, recent_questions, saved_units},
    store::rows,
};
use answer_vision::writing::{KINDS, same};
use chrono::{DateTime, Local, SecondsFormat, TimeDelta};
use regex::Regex;
use rusqlite::{Connection, params, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new("续写|应用文|另一篇|作文").unwrap());
static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[@＠]\S+").unwrap());
static PROMPT_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:老师[，,：: ]*)?(?:(?:这|那)(?:个|张)?(?:是|就是)|补发|补充|补上)?(?:刚才|刚刚|之前|前面)?(?:那[道篇张])?(?:作文|续写|应用文)?的?(?:原题|原文|题面|题目)(?:照片|图片)?[。！!，, ]*$").unwrap()
});

pub fn pending_from_history(
    db: &Connection,
    row: &Value,
    question: &Value,
    now: DateTime<Local>,
) -> WorkResult<Vec<Value>> {
    let words = writing::words(question);
    if writing::current_photos(question)
        .into_iter()
        .any(same::source_photo)
        || !NAMED.is_match(&words)
    {
        return Ok(Vec::new());
    }
    let since = (now - TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, false);
    let previous = rows(
        db,
        "SELECT id,context_plan FROM questions WHERE group_name=? AND student=? AND id<? AND status='SENT' AND created_at>=? ORDER BY id DESC",
        params![
            s(&row["group_name"]),
            s(&row["student"]),
            row["id"].as_i64(),
            since
        ],
    )?;
    let named: Vec<_> = KINDS
        .into_iter()
        .filter(|k| words.contains(&k.replace("读后续写", "续写")))
        .collect();
    for p in previous {
        let original = saved_units(&p);
        if original.is_empty() {
            continue;
        }
        let mut units: Vec<_> = original
            .into_iter()
            .filter(|u| {
                u["status"] == "pending" && (named.is_empty() || named.contains(&s(&u["kind"])))
            })
            .collect();
        for u in &mut units {
            u.as_object_mut().unwrap().shift_remove("delivery_end");
        }
        return Ok(units);
    }
    Ok(Vec::new())
}
fn text_of(db: &Connection, row: &Value, refs: &Value) -> WorkResult<String> {
    let ids = items(refs)
        .iter()
        .filter_map(|r| r[0].as_i64())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(String::new());
    }
    let sql = format!(
        "SELECT m.id,m.text FROM messages m JOIN questions q ON q.id=m.question_id WHERE q.group_name=? AND q.student=? AND q.id<=? AND m.id IN ({})",
        vec!["?"; ids.len()].join(",")
    );
    let mut args = vec![
        SqlValue::Text(s(&row["group_name"]).to_owned()),
        SqlValue::Text(s(&row["student"]).to_owned()),
        SqlValue::Integer(row["id"].as_i64().unwrap_or_default()),
    ];
    args.extend(ids.iter().copied().map(SqlValue::Integer));
    let texts = rows(db, &sql, params_from_iter(args))?
        .into_iter()
        .filter_map(|r| Some((r["id"].as_i64()?, s(&r["text"]).to_owned())))
        .collect::<HashMap<_, _>>();
    Ok(ids
        .iter()
        .map(|n| texts.get(n).map(String::as_str))
        .collect::<Option<Vec<_>>>()
        .map(|v| v.join(" "))
        .unwrap_or_default())
}
fn prompt_in_catalog<'a, F: FnMut(&str, &str, &str) -> bool>(
    unit: &Value,
    catalog: &[&'a Value],
    essay: &str,
    check: &mut F,
) -> Option<&'a Value> {
    let kind = s(&unit["kind"]);
    if !KINDS.contains(&kind) || essay.trim().is_empty() {
        return None;
    }
    let own: HashSet<_> = items(&unit["source_draft"])
        .iter()
        .filter_map(|r| r[0].as_i64())
        .collect();
    let found = catalog
        .iter()
        .copied()
        .rev()
        .filter(|p| {
            !p["id"].as_i64().is_some_and(|n| own.contains(&n))
                && same::prompt_mark(kind, s(&p["text"]))
        })
        .take(8)
        .filter(|p| same::source_photo(p) && check(kind, s(&p["text"]), essay))
        .collect::<Vec<_>>();
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}
/// The student's own words only say these are the original passage or question ("这是原文"),
/// mentions of the teacher aside.
fn prompt_only(words: &str) -> bool {
    let lines = words
        .lines()
        .map(|l| MENTION.replace_all(l, "").trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>();
    !lines.is_empty() && lines.iter().all(|l| PROMPT_ONLY.is_match(l))
}
/// Capitalised words a story uses as names: seen inside a sentence at least once (a pen circle
/// may read as "was(Mia") and never in lower case, so sentence openers such as "Once" or "After"
/// do not count.
fn story_names(text: &str) -> HashSet<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
    let words = WORD.find_iter(text).collect::<Vec<_>>();
    let lower = words
        .iter()
        .map(|m| m.as_str())
        .filter(|w| w.bytes().all(|b| b.is_ascii_lowercase()))
        .collect::<HashSet<_>>();
    words
        .iter()
        .filter(|m| {
            let w = m.as_str();
            w.len() >= 3
                && w.as_bytes()[0].is_ascii_uppercase()
                && w.as_bytes()[1..].iter().all(u8::is_ascii_lowercase)
                && !lower.contains(w.to_ascii_lowercase().as_str())
                && text[..m.start()]
                    .trim_end()
                    .chars()
                    .next_back()
                    .is_some_and(|c| {
                        !matches!(
                            c,
                            '.' | '!' | '?' | '。' | '！' | '？' | '"' | '“' | ':' | '：'
                        )
                    })
        })
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect()
}
/// The passage names someone the essay writes about.
fn names_character(passage: &str, essay: &str) -> bool {
    let essay = essay.to_ascii_lowercase();
    let words = essay
        .split(|c: char| !c.is_ascii_alphabetic())
        .collect::<HashSet<_>>();
    story_names(passage)
        .iter()
        .any(|n| words.contains(n.as_str()))
}
/// The passage of an essay reviewed without one (ticket 514: the essay came alone, the passage
/// arrived while the review was still going out, and the same-essay check could not tell): the
/// newest essay of this kind still waiting for its passage is the one when it is the only one in
/// its ticket and the passage names one of its characters (AA-056).
fn waiting_essay<'a>(
    db: &Connection,
    row: &Value,
    unit: &Value,
    earlier: &'a [Value],
    taken: &HashSet<String>,
) -> WorkResult<Option<&'a Value>> {
    let waiting = earlier
        .iter()
        .filter(|e| {
            e["kind"] == unit["kind"]
                && !truthy(&e["source_prompt"])
                && truthy(&e["source_draft"])
                && !taken.contains(&e["source_draft"].to_string())
        })
        .collect::<Vec<_>>();
    let Some(newest) = waiting.first() else {
        return Ok(None);
    };
    let [e] = waiting
        .iter()
        .filter(|e| e["origin"] == newest["origin"])
        .collect::<Vec<_>>()[..]
    else {
        return Ok(None);
    };
    let passage = text_of(db, row, &unit["source_prompt"])?;
    let essay = text_of(db, row, &e["source_draft"])?;
    Ok(names_character(&passage, &essay).then_some(*e))
}
/// An essay already reviewed against only part of its passage, the rest of which arrives now
/// (ticket 494: the answer sheet carried the last two lines and the paragraph openings, and the
/// full passage came 35 minutes later with "这是原文"). When the student only says these are the
/// original, the newest such essay of this kind is the one if the passage names one of its
/// characters; otherwise the same-essay check must single it out (AA-055).
fn reviewed_against_part<'a, F: FnMut(&str, &str, &str) -> bool>(
    db: &Connection,
    row: &Value,
    unit: &Value,
    earlier: &'a [Value],
    taken: &HashSet<String>,
    said_prompt: bool,
    check: &mut F,
) -> WorkResult<Option<&'a Value>> {
    let ids = |v: &Value| {
        items(v)
            .iter()
            .filter_map(|r| r[0].as_i64())
            .collect::<HashSet<_>>()
    };
    let pages = ids(&unit["source_prompt"]);
    let reviewed = earlier
        .iter()
        .filter(|e| {
            e["kind"] == unit["kind"]
                && truthy(&e["source_prompt"])
                && truthy(&e["source_draft"])
                && !taken.contains(&e["source_draft"].to_string())
                && !pages.is_subset(&ids(&e["source_prompt"]))
        })
        .collect::<Vec<_>>();
    let Some(newest) = reviewed.first() else {
        return Ok(None);
    };
    let kind = s(&unit["kind"]);
    let passage = text_of(db, row, &unit["source_prompt"])?;
    if said_prompt {
        let [e] = reviewed
            .iter()
            .filter(|e| e["origin"] == newest["origin"])
            .collect::<Vec<_>>()[..]
        else {
            return Ok(None);
        };
        let essay = text_of(db, row, &e["source_draft"])?;
        return Ok(names_character(&passage, &essay).then_some(*e));
    }
    let mut found = vec![];
    for e in reviewed {
        if check(kind, &passage, &text_of(db, row, &e["source_draft"])?) {
            found.push(e)
        }
    }
    Ok(match found[..] {
        [e] => Some(e),
        _ => None,
    })
}
/// The same essay: the shared check where it can tell, otherwise the passage names one of the
/// essay's characters.
fn same_story(kind: &str, passage: &str, essay: &str) -> bool {
    same::same_essay(kind, passage, essay).unwrap_or_else(|| names_character(passage, essay))
}
/// The passage photo for an essay the student typed out as text (ticket 806: the essay came as
/// text, its passage was the student's own photo from a ticket earlier that evening): this
/// student's own passage photo of that kind from the last day, when exactly one is the same
/// story (AA-178).
pub fn prompt_for_typed_draft<'a>(
    db: &Connection,
    row: &Value,
    question: &'a Value,
    kind: &str,
    essay: &str,
) -> WorkResult<Option<&'a Value>> {
    let owners: HashSet<_> = recent_questions(db, row)?
        .iter()
        .chain([row])
        .filter_map(|r| r["id"].as_i64())
        .collect();
    let catalog = items(&question["image_catalog"])
        .iter()
        .filter(|p| {
            p["question_id"]
                .as_i64()
                .is_some_and(|id| owners.contains(&id))
        })
        .collect::<Vec<_>>();
    let unit = json!({ "kind": kind });
    Ok(prompt_in_catalog(&unit, &catalog, essay, &mut |kind, passage, essay| {
        same_story(kind, passage, essay)
    }))
}
/// The essay a passage photo belongs to when the student typed the essay out earlier and it was
/// reviewed without its passage (ticket 811: the passage came after, and the student was asked to
/// send the essay again). Only the newest answered ticket of this student in the last day that
/// has a typed essay of this kind counts; it must hold exactly one, reviewed without a passage,
/// and be the same story. Returns the message id and its length in characters (AA-178).
pub fn typed_draft_for_prompt(
    db: &Connection,
    row: &Value,
    kind: &str,
    passage: &str,
) -> WorkResult<Option<(i64, usize)>> {
    if passage.trim().is_empty() {
        return Ok(None);
    }
    for earlier in recent_questions(db, row)? {
        if !matches!(s(&earlier["status"]), "SENT" | "HUMAN") {
            continue;
        }
        let Some(id) = earlier["id"].as_i64() else {
            continue;
        };
        let plan = rows(db, "SELECT plan FROM questions WHERE id=?", [id])?
            .pop()
            .and_then(|r| r["plan"].as_str().and_then(|p| serde_json::from_str::<Value>(p).ok()))
            .unwrap_or_default();
        let tasks = items(plan.get("tasks").unwrap_or(&plan))
            .iter()
            .filter(|t| t["type"] == kind)
            .collect::<Vec<_>>();
        let drafts = tasks
            .iter()
            .flat_map(|t| items(&t["writing_sources"]))
            .filter(|b| b["role"] == "draft")
            .filter_map(|b| b["id"].as_i64())
            .collect::<HashSet<_>>();
        if drafts.is_empty() {
            continue;
        }
        let prompted = tasks
            .iter()
            .flat_map(|t| items(&t["writing_sources"]))
            .any(|b| b["role"] == "prompt");
        let typed = rows(
            db,
            "SELECT id,text FROM messages WHERE question_id=? AND role='student' AND kind='text' ORDER BY id",
            [id],
        )?
        .into_iter()
        .filter(|m| m["id"].as_i64().is_some_and(|n| drafts.contains(&n)))
        .collect::<Vec<_>>();
        let [essay] = typed.as_slice() else {
            return Ok(None);
        };
        if prompted || drafts.len() != 1 {
            return Ok(None);
        }
        let text = s(&essay["text"]);
        return Ok(same_story(kind, passage, text)
            .then(|| essay["id"].as_i64().map(|n| (n, text.chars().count())))
            .flatten());
    }
    Ok(None)
}
pub fn pair_across<F>(
    db: &Connection,
    row: &Value,
    question: &Value,
    units: &[Value],
    mut local: F,
) -> WorkResult<Vec<Value>>
where
    F: FnMut(&str, &str) -> Option<bool>,
{
    let half = |u: &Value| truthy(&u["source_prompt"]) != truthy(&u["source_draft"]);
    if !units.iter().any(half) {
        return Ok(units.to_vec());
    }
    let recent = recent_questions(db, row)?;
    let owners: HashSet<_> = recent
        .iter()
        .chain([row])
        .filter_map(|r| r["id"].as_i64())
        .collect();
    let catalog = items(&question["image_catalog"])
        .iter()
        .filter(|p| {
            p["question_id"]
                .as_i64()
                .is_some_and(|id| owners.contains(&id))
        })
        .collect::<Vec<_>>();
    let earlier = recent
        .iter()
        .filter(|q| {
            matches!(
                s(&q["status"]),
                "SENT" | "SENDING" | "ANSWERED" | "HUMAN" | "SKIPPED"
            )
        })
        .flat_map(saved_units)
        .collect::<Vec<_>>();
    let mut check = |kind: &str, prompt: &str, draft: &str| {
        same::same_essay(kind, prompt, draft)
            .or_else(|| local(prompt, draft))
            .unwrap_or(false)
    };
    let said_prompt = prompt_only(&writing::words(question));
    let mut taken = HashSet::new();
    let mut out = Vec::new();
    for u in units {
        if !half(u) {
            out.push(u.clone());
            continue;
        }
        let (have, need) = if truthy(&u["source_prompt"]) {
            ("source_prompt", "source_draft")
        } else {
            ("source_draft", "source_prompt")
        };
        let kind = s(&u["kind"]);
        let mut matches = HashMap::new();
        for e in &earlier {
            let key = e[need].to_string();
            if e["kind"] != u["kind"]
                || !truthy(&e[need])
                || truthy(&e[have])
                || taken.contains(&key)
            {
                continue;
            }
            let orig = text_of(db, row, &u[have])?;
            let prior = text_of(db, row, &e[need])?;
            let (prompt, essay) = if have == "source_prompt" {
                (&orig, &prior)
            } else {
                (&prior, &orig)
            };
            if check(kind, prompt, essay) {
                matches.entry(key).or_insert(e);
            }
        }
        if matches.len() > 1 {
            out.push(u.clone());
            continue;
        }
        let mut joined = u.clone();
        joined["status"] = "pending".into();
        let mut found = matches.into_iter().next();
        if found.is_none()
            && have == "source_prompt"
            && let Some(e) = waiting_essay(db, row, u, &earlier, &taken)?
        {
            found = Some((e[need].to_string(), e));
        }
        if found.is_none()
            && have == "source_prompt"
            && let Some(e) =
                reviewed_against_part(db, row, u, &earlier, &taken, said_prompt, &mut check)?
        {
            // The new pages complete the passage the essay was reviewed against.
            joined["source_prompt"] = items(&u["source_prompt"])
                .iter()
                .chain(items(&e["source_prompt"]))
                .cloned()
                .collect::<Vec<_>>()
                .into();
            found = Some((e[need].to_string(), e));
        }
        if let Some((key, e)) = found {
            taken.insert(key);
            joined[need] = e[need].clone();
            if need == "source_draft" {
                joined["first"] = e["first"].clone();
                joined["last"] = e["last"].clone()
            }
            joined["label"] = [&u["label"], &e["label"]]
                .into_iter()
                .find(|v| truthy(v) && !s(v).contains("未标题"))
                .cloned()
                .unwrap_or_else(|| {
                    if truthy(&u["label"]) {
                        u["label"].clone()
                    } else {
                        e["label"].clone()
                    }
                });
            joined["paired_from"] = json!({"question":e["origin"],"unit":e["unit"]});
            if let Some(delivered) = delivered_essay(db, row, e)? {
                joined["paired_from"]["delivered"] = delivered
            }
        } else {
            let source = text_of(db, row, &u[have])?;
            let page = if need == "source_prompt" {
                prompt_in_catalog(u, &catalog, &source, &mut check)
            } else {
                let excluded: HashSet<_> = items(&u[have])
                    .iter()
                    .chain(
                        earlier
                            .iter()
                            .filter(|e| e["kind"] == u["kind"])
                            .flat_map(|e| items(&e["source_draft"])),
                    )
                    .filter_map(|r| r[0].as_i64())
                    .collect();
                let candidates = catalog
                    .iter()
                    .copied()
                    .rev()
                    .filter(|p| !p["id"].as_i64().is_some_and(|n| excluded.contains(&n)))
                    .take(8)
                    .filter(|p| {
                        same::draft_evidence(kind, &source, p)
                            && check(kind, &source, s(&p["text"]))
                    })
                    .collect::<Vec<_>>();
                if candidates.len() == 1 {
                    Some(candidates[0])
                } else {
                    None
                }
            };
            let Some(p) = page else {
                out.push(u.clone());
                continue;
            };
            let location = if need == "source_prompt" {
                "题面"
            } else {
                "习作正文"
            };
            joined[need] = json!([[p["id"], format!("原照片里与本题对应的{kind}{location}")]]);
            joined["paired_from"] = json!({"question":p["question_id"],"photo":p["id"]});
        }
        out.push(joined)
    }
    Ok(out)
}
pub fn supplementary_tasks(question: &Value, tasks: &[Value], units: &[Value]) -> Vec<Value> {
    let pages: HashSet<_> = units
        .iter()
        .filter(|u| truthy(&u["paired_from"]["delivered"]))
        .flat_map(|u| items(&u["prompt"]))
        .filter_map(|r| r[0].as_i64())
        .collect();
    if pages.is_empty() {
        return tasks.to_vec();
    }
    let words = writing::words(question);
    if (!words.trim().is_empty() && !PROMPT_ONLY.is_match(words.trim()))
        || (words.trim().is_empty()
            && items(&question["parts"])
                .iter()
                .any(|p| p["kind"] == "image" && p["role"] != "context"))
    {
        return tasks.to_vec();
    }
    tasks
        .iter()
        .filter(|t| {
            items(&t["images"]).is_empty()
                || items(&t["images"])
                    .iter()
                    .any(|p| p.as_i64().is_none_or(|id| !pages.contains(&id)))
        })
        .cloned()
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    // A grammar exercise shares the photo with the passage, as on a real exam page.
    const PASSAGE: &str = "Choosing Hangzhou as the host city carries symbolism. Many firms settled in Hangzhou.\n\
        I lived in an old apartment where the walls were thin. For weeks the baby upstairs cried at night.\n\
        I stormed to the fourth floor. A young woman stood there, eyes red. She told me her name was(Nora.\n\
        In her arms was a tiny baby, crying nonstop. My anger melted away instantly. A familiar";
    const SHEET: &str = "rhythm surfaced in my mind as I saw her rock the baby.\n\
        Paragraph 1: \"Let me fetch it for you,\" I said and rushed downstairs.\n\
        Paragraph 2: The neighbors responded to my post and agreed to gather at 4B instantly.";
    const ESSAY: &str = "Paragraph 1: \"Let me fetch it for you,\" I said and rushed downstairs. Meanwhile Nora \
        was moved. I carried the chair upstairs and Nora rocked the baby in it until he fell asleep. \
        Then I posted in the group chat. Paragraph 2: The neighbors responded to my post and came to 4B.";

    fn store(essays: &[(i64, &str)]) -> Store {
        stored(essays, json!([[11, "中部至下半"]]))
    }
    /// The essays were reviewed with `prompt` as their passage; an empty list means none.
    fn stored(essays: &[(i64, &str)], prompt: Value) -> Store {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection();
        let units = essays
            .iter()
            .enumerate()
            .map(|(i, (draft, label))| {
                json!({"kind":"读后续写","label":label,"status":"answered","unit":i + 1,"origin":1,
                    "source_prompt":prompt,"source_draft":[[draft,"上半至下半"]],
                    "first":"Let me fetch","last":"came to 4B."})
            })
            .collect::<Vec<_>>();
        db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,status,context_plan) VALUES(1,'Example group','Learner','读后续写','2026-01-15T09:00:00+09:00','SENT',?)", [json!({"writing_units":units}).to_string()]).unwrap();
        db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,status) VALUES(2,'Example group','Learner','读后续写','2026-01-15T09:35:00+09:00','CLASSIFYING')", []).unwrap();
        for (id, q, text) in [
            (10, 1, ESSAY),
            (
                12,
                1,
                "Grace opened the door. Grace smiled at the old man and Grace waved.",
            ),
            (11, 1, SHEET),
            (20, 2, PASSAGE),
        ] {
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,seen_at) VALUES(?,?,'Example group','Learner','left','student','image',?,'2026-01-15T09:00:00+09:00')", params![id, q, text]).unwrap();
        }
        store
    }
    fn pair(store: &Store, said: &[&str]) -> Value {
        let row = json!({"id":2,"group_name":"Example group","student":"Learner",
            "created_at":"2026-01-15T09:35:00+09:00"});
        let mut parts = said
            .iter()
            .enumerate()
            .map(|(i, t)| json!({"id":30 + i,"question_id":2,"kind":"text","role":"student","text":t}))
            .collect::<Vec<_>>();
        parts.push(json!({"id":20,"question_id":2,"kind":"image","role":"student"}));
        let question = json!({"id":2,"parts":parts,"image_catalog":[]});
        let unit = json!({"kind":"读后续写","label":"读后续写·邻里噪音","status":"仅题面","unit":1,
            "origin":2,"prompt":[[1,"下半"]],"draft":[],"source_prompt":[[20,"下半"]],"source_draft":[]});
        let out = pair_across(store.connection(), &row, &question, &[unit], |_, _| None).unwrap();
        out[0].clone()
    }

    #[test]
    fn fs_ticket_031_original_sent_after_the_review_joins_that_essay() {
        let store = store(&[(10, "读后续写·育儿")]);
        let joined = pair(&store, &["这是原文", "@晨晨老师"]);
        assert_eq!(joined["status"], "pending");
        assert_eq!(
            joined["source_prompt"],
            json!([[20, "下半"], [11, "中部至下半"]])
        );
        assert_eq!(joined["source_draft"], json!([[10, "上半至下半"]]));
        assert_eq!(joined["paired_from"]["question"], 1);
        // Asked something else, nothing names the essay: the same-essay check decides, as before.
        assert_eq!(pair(&store, &["老师这篇怎么写"])["status"], "仅题面");
    }

    #[test]
    fn fs_ticket_032_original_that_names_nobody_in_the_essay_or_two_essays_stay_apart() {
        // The newest reviewed essay is about someone else.
        let other = store(&[(12, "读后续写·开门")]);
        assert_eq!(pair(&other, &["这是原文"])["status"], "仅题面");
        // Two essays were reviewed in that ticket: which one this passage belongs to is unclear.
        let two = store(&[(10, "读后续写·育儿"), (12, "读后续写·开门")]);
        assert_eq!(pair(&two, &["这是原文"])["status"], "仅题面");
        assert!(prompt_only("这是原文\n＠晨晨老师"));
        assert!(!prompt_only("这是原文，帮我再改一下"));
        assert!(!prompt_only("@晨晨老师"));
    }

    #[test]
    fn fs_ticket_034_passage_naming_the_essay_waiting_for_it_joins_that_essay() {
        // AA-056, ticket 514: the essay was reviewed without its passage; the passage came while
        // the review was going out, with other words around it, and the same-essay check could
        // not tell. Its character names the essay, so the two are put together.
        let waiting = stored(&[(10, "读后续写·育儿")], json!([]));
        let joined = pair(
            &waiting,
            &["老师这是咱们作文原文", "老师我写完了，没有后面了"],
        );
        assert_eq!(joined["status"], "pending");
        assert_eq!(joined["source_prompt"], json!([[20, "下半"]]));
        assert_eq!(joined["source_draft"], json!([[10, "上半至下半"]]));
        assert_eq!(joined["paired_from"]["question"], 1);
        // An essay about someone else, or two essays in that ticket, stay apart.
        let other = stored(&[(12, "读后续写·开门")], json!([]));
        assert_eq!(pair(&other, &["老师这是原文"])["status"], "仅题面");
        let two = stored(&[(10, "读后续写·育儿"), (12, "读后续写·开门")], json!([]));
        assert_eq!(pair(&two, &["老师这是原文"])["status"], "仅题面");
    }

    const SIMON: &str = "阅读下面材料，根据其内容和所给段落开头语续写两段。\n\
        When the family reached the park, the boy shrugged. Mum smiled at Simon and handed him the glasses.\n\
        Paragraph 1: \"Surprise!\" said Mum.";
    const TYPED: &str = "\"Surprise!\" said Mum with a grin. Simon put on the glasses and looked up. \
        The sky turned dark and Simon held his breath.";
    const GRACE: &str = "阅读下面材料，根据其内容和所给段落开头语续写两段。\n\
        The old man waved at Grace. Later that day the door opened for Grace.";

    fn typed_store(plan: Value) -> Store {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection();
        db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,status,plan) VALUES(1,'Example group','Learner','读后续写','2026-01-15T09:00:00+09:00','SENT',?)", [plan.to_string()]).unwrap();
        db.execute("INSERT INTO questions(id,group_name,student,kind,created_at,status) VALUES(2,'Example group','Learner','读后续写','2026-01-15T09:35:00+09:00','ANSWERING')", []).unwrap();
        for (id, text) in [(10, TYPED), (11, "老师，这是我刚写的续写")] {
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,seen_at) VALUES(?,1,'Example group','Learner','left','student','text',?,'2026-01-15T09:00:00+09:00')", params![id, text]).unwrap();
        }
        store
    }

    // AA-178: the essay was typed out as text. Ticket 806 had the student's own passage photo from
    // an earlier ticket but reviewed without it; ticket 811 then brought the passage alone and the
    // student was asked to send the essay again.
    #[test]
    fn fs_ticket_111_typed_essay_and_its_passage_photo_find_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("page.png");
        std::fs::write(&photo, b"synthetic").unwrap();
        let path = photo.to_str().unwrap();
        let row = json!({"id":2,"group_name":"Example group","student":"Learner",
            "created_at":"2026-01-15T09:35:00+09:00"});
        let page = |id: i64, q: i64, text: &str| {
            json!({"id":id,"question_id":q,"image_number":id - 19,"text":text,"image_path":path})
        };
        let found = |store: &Store, pages: Vec<Value>| {
            let question = json!({ "image_catalog": pages });
            prompt_for_typed_draft(store.connection(), &row, &question, "读后续写", TYPED)
                .unwrap()
                .and_then(|p| p["id"].as_i64())
        };

        // Typed essay first: the student's own passage photo of the same story.
        let store = typed_store(json!([]));
        assert_eq!(found(&store, vec![page(20, 1, SIMON)]), Some(20));
        // Not another story, not someone else's photo, not one of two candidates.
        assert_eq!(found(&store, vec![page(21, 1, GRACE)]), None);
        assert_eq!(found(&store, vec![page(22, 9, SIMON)]), None);
        assert_eq!(found(&store, vec![page(20, 1, SIMON), page(23, 1, SIMON)]), None);

        // Passage second: the typed essay reviewed without its passage.
        let draft = json!({"role":"draft","id":10,"span":[0,999]});
        let request = json!({"role":"request","id":11,"span":[0,12]});
        let store = typed_store(json!([{"type":"读后续写","writing_sources":[draft, request]}]));
        let db = store.connection();
        assert_eq!(
            typed_draft_for_prompt(db, &row, "读后续写", SIMON).unwrap(),
            Some((10, TYPED.chars().count()))
        );
        assert_eq!(typed_draft_for_prompt(db, &row, "读后续写", GRACE).unwrap(), None);
        assert_eq!(typed_draft_for_prompt(db, &row, "应用文", SIMON).unwrap(), None);
        // An essay already reviewed against its passage is not reviewed again.
        let prompt = json!({"role":"prompt","id":30,"span":[0,99]});
        let store = typed_store(json!([{"type":"读后续写","writing_sources":[draft, prompt]}]));
        assert_eq!(
            typed_draft_for_prompt(store.connection(), &row, "读后续写", SIMON).unwrap(),
            None
        );
    }
}
