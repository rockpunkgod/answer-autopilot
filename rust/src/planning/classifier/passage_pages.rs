//! Recover an unassigned passage page using only the final tasks' original evidence.
use super::{HashSet, LazyLock, Regex, Value, is_objective, items, s, selected, truthy};
use crate::{cursor::ledger::event_timestamp_value, worker::marking::writing_page};
use std::collections::HashMap;

static COMMON: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    "a an the at by of on to in or and as if but for nor so yet i he it we you my his her
     our their its your she they me us him them is am are was were be been being do did does
     has had have can may might could would should shall will must no not yes how what why
     who whom whose where when which that this these those then than there here from into
     over with without about after before above below out most more less very such some all
     many much one two each both other others another also only first last new now later
     between during through though although because however instead therefore while since
     people person someone something everyone anything often always usually sometimes never
     following according author writer paragraph paragraphs passage passages article text
     answer answers correct choice choices choose option options question questions reading
     sentence sentences underlined word words statement statements best title main idea
     example meaning probably likely suggest suggests infer inferred based read section blank
     blanks information suitable reason describe describes mentioned different important"
        .split_whitespace()
        .collect()
});

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
static PLURAL_INITIALISM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z]{3,}s\b").unwrap());
static PAGE_HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[A-D]\s+").unwrap());

// Capitalization identifies names on the orphan. Compare whole words/phrases on every
// task regardless of case, so an OCR casing difference cannot create a unique owner.
fn visit_terms(
    text: &str,
    acronym_plurals: &HashSet<String>,
    mut visit: impl FnMut(String, bool, bool),
) {
    for line in text.lines() {
        let mut previous: Option<regex::Match<'_>> = None;
        for word in WORD.find_iter(line) {
            let raw = word.as_str();
            let capital = raw.as_bytes()[0].is_ascii_uppercase();
            let mut lower = raw.to_ascii_lowercase();
            if acronym_plurals.contains(&lower) {
                lower.pop();
            }
            let gap = previous.map(|p| &line[p.end()..word.start()]);
            if raw.len() >= 3 && !COMMON.contains(lower.as_str()) {
                let mid_sentence =
                    gap.is_some_and(|g| !g.contains(['.', '!', '?', '。', '！', '？']));
                visit(lower, capital, mid_sentence);
            }
            if let Some(prev) = previous
                && gap.is_some_and(|g| g.chars().all(char::is_whitespace))
                && prev.as_str().len() >= 2
                && raw.len() >= 2
            {
                let pair = format!("{} {raw}", prev.as_str()).to_ascii_lowercase();
                let first = prev.as_str().to_ascii_lowercase();
                visit(
                    pair,
                    capital && prev.as_str().as_bytes()[0].is_ascii_uppercase(),
                    (!COMMON.contains(first.as_str()) || first == "new")
                        && !COMMON.contains(raw.to_ascii_lowercase().as_str())
                        && !line[..prev.start()].trim().is_empty(),
                );
            }
            previous = Some(word);
        }
    }
}

#[derive(Default)]
struct Anchor {
    tasks: HashSet<usize>,
    unassigned_pages: HashSet<i64>,
    in_description: bool,
    assigned_mentions: usize,
}

impl Anchor {
    fn owner(&self, page: i64, repeated_capitals: bool) -> Option<usize> {
        if self.tasks.len() == 1
            && self.unassigned_pages.len() == 1
            && self.unassigned_pages.contains(&page)
            && (self.in_description || (repeated_capitals && self.assigned_mentions >= 2))
        {
            self.tasks.iter().next().copied()
        } else {
            None
        }
    }
}

fn repeated_names(text: &str, acronym_plurals: &HashSet<String>) -> Vec<(String, bool)> {
    let mut counts = HashMap::new();
    let text = PAGE_HEADING.replace(text, "");
    visit_terms(&text, acronym_plurals, |term, capital, eligible| {
        let (count, capitals, is_name) = counts.entry(term).or_insert((0usize, 0usize, false));
        *count += 1;
        *capitals += usize::from(capital);
        *is_name |= capital && eligible;
    });
    counts
        .into_iter()
        .filter_map(|(name, (n, capitals, proper))| {
            (proper && n >= 2).then_some((name, capitals >= 2))
        })
        .collect()
}

/// Called after writing and request binding, before the plan is persisted. Return INFO messages.
pub fn attach(q: &Value, tasks: &mut [Value], ctx: &mut Value) -> Vec<String> {
    if !matches!(s(&ctx["scope"]), "specific" | "new") || truthy(&q["resend"]) {
        return vec![];
    }
    let catalog = items(&q["image_catalog"]);
    let mut used = selected(tasks);
    let assigned = |p: &&Value| {
        p["image_number"]
            .as_i64()
            .is_some_and(|n| used.contains(&n))
    };
    let mut paths: HashSet<_> = catalog
        .iter()
        .filter(assigned)
        .filter_map(|p| p["image_path"].as_str().filter(|s| !s.is_empty()))
        .collect();
    let assigned_ids: HashSet<_> = catalog
        .iter()
        .filter(assigned)
        .filter_map(|p| p["id"].as_i64())
        .collect();
    let unused: Vec<_> = catalog
        .iter()
        .filter(|p| {
            p["question_id"] == q["id"]
                && p["role"] == "student"
                && p["kind"] == "image"
                && p["image_number"]
                    .as_i64()
                    .is_some_and(|n| !used.contains(&n))
                && !p["crop_source_id"]
                    .as_i64()
                    .is_some_and(|id| assigned_ids.contains(&id))
                && !items(&ctx["coverage"]).iter().any(|c| {
                    c["image"] == p["image_number"]
                        && (c["skipped"] == true
                            || ["重复", "重发"]
                                .iter()
                                .any(|word| s(&c["note"]).contains(word)))
                })
        })
        .collect();
    if unused.is_empty() {
        return vec![];
    }
    // Count evidence against the original plan and the entire catalog, including unused pages.
    // A plural initialism on an orphan can be singular in the task description.
    // Normalize that spelling throughout the catalog, including lower-case OCR.
    let acronym_plurals = unused
        .iter()
        .flat_map(|p| {
            PLURAL_INITIALISM
                .find_iter(s(&p["text"]))
                .map(|m| m.as_str().to_ascii_lowercase())
        })
        .collect();
    let unused: Vec<_> = unused
        .into_iter()
        .map(|p| (p, repeated_names(s(&p["text"]), &acronym_plurals)))
        .collect();
    let mut anchors: HashMap<_, Anchor> = unused
        .iter()
        .flat_map(|(_, names)| {
            names
                .iter()
                .map(|(name, _)| (name.as_str(), Anchor::default()))
        })
        .collect();
    let mut assigned_pages = vec![Vec::new(); tasks.len()];
    let mut page_tasks: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, task) in tasks.iter().enumerate() {
        for field in ["material", "focus"] {
            visit_terms(s(&task[field]), &acronym_plurals, |term, _, _| {
                if let Some(a) = anchors.get_mut(term.as_str()) {
                    a.tasks.insert(i);
                    a.in_description = true;
                }
            });
        }
        for n in items(&task["images"]).iter().filter_map(Value::as_i64) {
            page_tasks.entry(n).or_default().push(i);
        }
    }
    let mut indexed = HashSet::new();
    for p in catalog {
        let Some(n) = p["image_number"].as_i64() else {
            continue;
        };
        if !indexed.insert(n) {
            continue;
        }
        let owners = page_tasks.get(&n);
        if let Some(owners) = owners {
            for &i in owners {
                assigned_pages[i].push((n, event_timestamp_value(&p["seen_at"])));
            }
        }
        visit_terms(s(&p["text"]), &acronym_plurals, |term, _, _| {
            if let Some(a) = anchors.get_mut(term.as_str()) {
                if let Some(owners) = owners {
                    a.tasks.extend(owners);
                    a.assigned_mentions += 1;
                } else {
                    a.unassigned_pages.insert(n);
                }
            }
        });
    }
    let mut notes = Vec::new();
    for (page, names) in &unused {
        let number = page["image_number"].as_i64().unwrap();
        if !used.insert(number)
            || page["image_path"]
                .as_str()
                .filter(|p| !p.is_empty())
                .is_some_and(|p| !paths.insert(p))
        {
            continue;
        }
        let at = event_timestamp_value(&page["seen_at"]);
        let candidates: HashSet<_> = names
            .iter()
            .filter_map(|(name, capitals)| anchors[name.as_str()].owner(number, *capitals))
            .filter(|&i| {
                is_objective(s(&tasks[i]["type"]))
                    && assigned_pages[i].iter().any(|&(n, time)| {
                        number.abs_diff(n) == 1
                            || at.zip(time).is_some_and(|(a, b)| (a - b).abs() <= 60.0)
                    })
            })
            .collect();
        if candidates.len() == 1
            && let Some(&i) = candidates.iter().next()
            && !writing_page(page)
        {
            let task = &mut tasks[i];
            if !task["images"].is_array() {
                task["images"] = Value::Array(vec![]);
            }
            let images = task["images"].as_array_mut().unwrap();
            let pos = images
                .iter()
                .position(|n| n.as_i64().is_some_and(|n| n > number))
                .unwrap_or(images.len());
            images.insert(pos, number.into());
            if !items(&ctx["source_question_ids"]).contains(&q["id"]) {
                let mut sources = items(&ctx["source_question_ids"]).to_vec();
                sources.push(q["id"].clone());
                ctx["source_question_ids"] = sources.into();
            }
            let title = task["material"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(s(&task["type"]));
            notes.push(format!(
                "图片{number}按共同词并入《{title}》（重复专名仅匹配该任务，图片同批或相邻）"
            ));
        } else {
            notes.push(format!("图片{number}未用上：没有可明确匹配的原文任务"));
        }
    }
    notes
}
