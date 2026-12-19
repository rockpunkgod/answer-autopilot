//! A page whose original turned up after the explanation went out. The planner sees the other
//! pages of that ticket too, and once made up for the whole of it (ticket 903 replayed).
use super::*;
use std::collections::BTreeMap;

/// What the earlier ticket said about each question number.
struct Earlier {
    done: BTreeSet<u32>,
    open: BTreeSet<u32>,
    /// The kinds of exercise it planned a number under.
    kinds: BTreeMap<u32, BTreeSet<String>>,
}

impl Earlier {
    fn read(old: &Value, grammar: bool) -> Result<Self, String> {
        let (mut done, mut open) = (BTreeSet::new(), BTreeSet::new());
        for (number, _, words) in crate::segments::summary_items(s(&old["summary"]), false, grammar, false)? {
            if let Ok(n) = number.parse() {
                if words.contains("待定") { &mut open } else { &mut done }.insert(n);
            }
        }
        // The same number in two passages: as long as one is open, it is not settled.
        done.retain(|n| !open.contains(n));
        let plan: Value = serde_json::from_str(s(&old["plan"])).unwrap_or_default();
        let mut kinds = BTreeMap::<u32, BTreeSet<String>>::new();
        for task in items(plan.get("tasks").unwrap_or(&plan)) {
            for n in named(s(&task["targets"]))? {
                kinds.entry(n).or_default().insert(s(&task["type"]).to_owned());
            }
        }
        Ok(Self { done, open, kinds })
    }
}

/// The stems printed under each number on some pages.
fn stems<'a>(pages: impl Iterator<Item = &'a Value>) -> BTreeMap<u32, Vec<String>> {
    let mut all = BTreeMap::<u32, Vec<String>>::new();
    for page in pages {
        for (n, found) in photo::printed(s(&page["text"])) {
            if let Ok(n) = u32::try_from(n) {
                all.entry(n).or_default().extend(found.into_iter().map(|(_, stem)| stem));
            }
        }
    }
    all
}

/// Only what is on a page found now, and was not explained then.
pub(super) fn keep(q: &Value, tasks: Vec<Value>) -> Result<Vec<Value>, String> {
    let catalog = items(&q["image_catalog"]);
    let own = |p: &&Value| p["question_id"] == q["id"];
    let pages: BTreeSet<i64> = catalog.iter().filter(own).filter_map(|p| p["image_number"].as_i64()).collect();
    let (here, there) = (stems(catalog.iter().filter(own)), stems(catalog.iter().filter(|p| !own(p))));
    // Exercise books begin every passage at 1: one number, two questions.
    let another = |n: &u32| {
        here.get(n).zip(there.get(n)).is_some_and(|(a, b)| {
            !a.iter().any(|a| b.iter().any(|b| photo::same_label(a, b)))
        })
    };
    let source = &q["context_plan"]["photo_makeup_of"];
    let none = Value::Null;
    let old = items(&q["history"]).iter().find(|h| h["id"] == *source).unwrap_or(&none);
    let mut kept = vec![];
    for mut task in tasks {
        let kind = s(&task["type"]).to_owned();
        let images = items(&task["images"]);
        let on_page = images.iter().any(|n| n.as_i64().is_some_and(|n| pages.contains(&n)));
        let asked = named(s(&task["targets"]))?;
        // Without a page, an essay or a question of method is the one already answered.
        let alone = pages.len() == catalog.len();
        if !on_page && (!images.is_empty() || asked.is_empty() && !is_objective(&kind) && !alone) {
            continue;
        }
        if is_writing(&kind) || asked.is_empty() && !is_objective(&kind) {
            kept.push(task);
            continue;
        }
        let earlier = Earlier::read(old, kind == "语法填空")?;
        let left: BTreeSet<u32> = if asked.is_empty() {
            // Of the open questions those on this page; without any, the page as it was planned.
            earlier.open.iter().copied().filter(|n| here.contains_key(n)).collect()
        } else {
            let settled = |n: &u32| {
                earlier.done.contains(n)
                    && earlier.kinds.get(n).is_none_or(|kinds| kinds.contains(&kind))
                    && !another(n)
            };
            asked.iter().copied().filter(|n| !settled(n)).collect()
        };
        if left.is_empty() && !asked.is_empty() {
            continue;
        }
        if left != asked {
            task["targets"] = targets(&left).into();
        }
        kept.push(task);
    }
    Ok(kept)
}

#[test]
fn fs_ticket_125_a_make_up_for_a_found_page_leaves_out_what_was_explained() {
    let page = |n: i64, ticket: i64, text: &str| json!({"image_number":n,"question_id":ticket,"text":text});
    let plan = |tasks: Value| tasks.to_string();
    let q = json!({"id":9,"context_plan":{"late_original":true,"photo_makeup_of":3},
        "image_catalog":[page(1, 3, "23. Where is this text most probably taken from?"), page(2, 3, ""),
            page(3, 9, "29. What does paragraph 3 mainly talk about?\n31. Which of the following is the best title?")],
        "history":[{"id":3,"summary":"【A篇】22 待定\n23 A A brochure；【C篇】29 待定\n31 待定；【D篇】32 A Changing trends.\n34 C",
            "plan":plan(json!([{"type":"阅读理解","targets":"22,23"},{"type":"阅读理解","targets":"29,31"},{"type":"阅读理解","targets":"32,34"}]))}]});
    let task = |kind: &str, targets: &str, images: Value| json!({"type":kind,"targets":targets,"images":images});
    let reading = |targets: &str, images: Value| task("阅读理解", targets, images);
    let keep = |q: &Value, tasks: Vec<Value>| {
        keep(q, tasks).unwrap().iter().map(|t| s(&t["targets"]).to_owned()).collect::<Vec<_>>()
    };
    // The whole ticket was planned again: what is left is the two open questions.
    assert_eq!(
        keep(&q, vec![reading("23", json!([1, 2])), reading("29,31", json!([2, 3])), reading("32,34", json!([2, 3]))]),
        ["29,31"]
    );
    // One task over everything, or none by number: question 22 is open on another page.
    assert_eq!(keep(&q, vec![reading("23,29,31,32,34", json!([3]))]), ["29,31"]);
    assert_eq!(keep(&q, vec![reading("全部可见题", json!([3]))]), ["29,31"]);
    // A question the earlier explanation did not even mention is on the new page.
    assert_eq!(keep(&q, vec![reading("30", json!([3]))]), ["30"]);
    assert!(keep(&q, vec![reading("23", json!([]))]).is_empty());
    // Question 22 stayed open too, hidden by a hand on a page that was read: no page found helps.
    assert!(keep(&q, vec![reading("22", json!([1, 2]))]).is_empty());
    // An essay or a method explained then, beside the page that was missing.
    assert!(keep(&q, vec![task("应用文", "全部", json!([1])), task("应用文", "全部", json!([])), task("客观题方法", "全部", json!([]))]).is_empty());
    assert_eq!(keep(&q, vec![task("应用文", "全部", json!([3]))]), ["全部"]);

    // Two passages that both begin at 1, and a grammar exercise with the numbers of a cloze.
    let q = json!({"id":9,"context_plan":{"late_original":true,"photo_makeup_of":3},
        "image_catalog":[page(1, 3, "1. Why did the boy leave the village?\n3. What can we learn about the teacher?"),
            page(2, 9, "1. What made the bridge famous at once?\n3. How did the workers solve the problem?")],
        "history":[{"id":3,"summary":"【第一篇】1 B，3 D；【第二篇】待定","plan":plan(json!([{"type":"阅读理解","targets":"1,3"},{"type":"阅读理解","targets":"全部"}]))}]});
    assert_eq!(keep(&q, vec![reading("1,3", json!([2]))]), ["1,3"]);
    assert_eq!(keep(&q, vec![reading("全部", json!([2]))]), ["全部"]);
    assert_eq!(keep(&q, vec![task("完形填空", "1,3", json!([2]))]), ["1,3"]);
    // Also where no stem could be read on either page.
    let mut unread = q.clone();
    for page in unread["image_catalog"].as_array_mut().unwrap() {
        page["text"] = "".into();
    }
    assert_eq!(keep(&unread, vec![task("完形填空", "1,3", json!([2]))]), ["1,3"]);
    // The same two questions photographed twice were explained.
    let mut twice = q.clone();
    twice["image_catalog"][1]["text"] = twice["image_catalog"][0]["text"].clone();
    assert!(keep(&twice, vec![reading("1,3", json!([2]))]).is_empty());
}
