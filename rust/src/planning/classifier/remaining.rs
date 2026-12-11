use super::*;

fn passage(title: &str) -> Option<&str> {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z])([a-d])\s*(?:篇|$)|(?:passage|阅读)\s*([a-d])\b").unwrap()
    });
    let label = LABEL.captures(title)?;
    Some(label.get(1).or_else(|| label.get(2))?.as_str())
}

// The same number can belong to two passages, even on a single photo. Prefer
// material identity, then stable source-page IDs to resolve changed model titles.
fn identity(
    old: &Value,
    task: &Value,
    catalog: &[Value],
    delivered: &[Value],
    planned: &[Value],
) -> Option<(bool, bool)> {
    if old["type"] != task["type"] {
        return None;
    }
    let (a, b) = (s(&old["material"]), s(&task["material"]));
    let labels = passage(a).zip(passage(b));
    if labels.is_some_and(|(a, b)| !a.eq_ignore_ascii_case(b)) {
        return None;
    }
    let title = labels.is_some() || photo::same_label(a, b);
    let page = catalog.iter().any(|p| {
        items(&task["images"]).contains(&p["image_number"])
            && items(&old["page_ids"]).contains(&p["id"])
    });
    // A planner may describe one article by its opening and later by its title.
    // Its source page identifies it only when both plans give that page to a
    // single article of this type. Two articles can even share the same numbers.
    let unique_page = !title
        && page
        && catalog.iter().any(|p| {
            items(&old["page_ids"]).contains(&p["id"])
                && items(&task["images"]).contains(&p["image_number"])
                && delivered
                    .iter()
                    .filter(|t| {
                        t["type"] == old["type"] && items(&t["page_ids"]).contains(&p["id"])
                    })
                    .count()
                    == 1
                && planned
                    .iter()
                    .filter(|t| {
                        t["type"] == task["type"]
                            && items(&t["images"]).contains(&p["image_number"])
                    })
                    .count()
                    == 1
        });
    let generic = |name: &str| name.is_empty() || name == s(&task["type"]);
    // One photo may contain two named texts of the same type. A shared photo
    // alone cannot override their different titles. With unnamed material,
    // the caller requires a unique match for the number across the batch.
    let comparable_pages =
        !items(&old["page_ids"]).is_empty() && !items(&task["images"]).is_empty();
    (title || unique_page || (generic(a) || generic(b)) && (page || !comparable_pages))
        .then_some((title, page))
}

pub(super) fn subtract(
    tasks: Vec<Value>,
    context: &Value,
    catalog: &[Value],
) -> Result<Vec<Value>, String> {
    let numbers = tasks
        .iter()
        .map(|t| named(s(&t["targets"])))
        .collect::<Result<Vec<_>, _>>()?;
    let mut removed = vec![BTreeSet::new(); tasks.len()];
    let mut whole = vec![false; tasks.len()];
    let delivered = items(&context["delivered_tasks"]);
    for old in delivered {
        let mut candidates: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                identity(old, t, catalog, delivered, &tasks).map(|score| (i, score))
            })
            .collect();
        if candidates.iter().any(|(_, score)| score.0) {
            candidates.retain(|(_, score)| score.0);
        }
        let targets = s(&old["targets"]);
        if matches!(
            targets.trim(),
            "全部" | "全篇" | "整篇" | "全部可见题" | "全部题"
        ) {
            for &(i, (title, page)) in &candidates {
                if candidates.len() == 1 || title && (page || items(&old["page_ids"]).is_empty()) {
                    whole[i] = true;
                }
            }
        } else {
            for n in named(targets)? {
                let matches = candidates
                    .iter()
                    .filter(|(i, _)| numbers[*i].is_empty() || numbers[*i].contains(&n));
                let best = matches.clone().map(|(_, score)| score).max();
                let mut winners = matches.filter(|(_, score)| Some(score) == best);
                if let Some((i, _)) = winners.next()
                    && winners.next().is_none()
                {
                    removed[*i].insert(n);
                }
            }
        }
    }
    let mut remaining = Vec::new();
    for (i, mut task) in tasks.into_iter().enumerate() {
        if whole[i] {
            continue;
        }
        if !removed[i].is_empty() {
            if numbers[i].is_empty() {
                // Some printed numbers are illegible. Keep the visible remainder
                // and carry explicit exclusions separately from the positive targets.
                task["targets"] = "本篇尚未讲解的可见题".into();
                task["excluded_targets"] = json!(removed[i]);
                task["focus"] = format!(
                    "{} 已经讲过第 {} 题，只讲本篇其余可见题。",
                    s(&task["focus"]),
                    targets(&removed[i])
                )
                .into();
            } else {
                let left: BTreeSet<_> = numbers[i].difference(&removed[i]).copied().collect();
                if left.is_empty() {
                    continue;
                }
                task["targets"] = targets(&left).into();
            }
        }
        remaining.push(task);
    }
    Ok(remaining)
}
