//! Assign physical pen marks before editing any U2 item: a row losing a mark
//! can simultaneously receive another row's correction.
use super::*;
mod layout;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reading,
    Cloze,
}

fn kind(material: &Value) -> Option<Kind> {
    match text(&material["type"]) {
        "阅读理解" | "其他" => Some(Kind::Reading),
        "完形填空" => Some(Kind::Cloze),
        _ => None,
    }
}

pub(super) fn eligible(v: &Value) -> bool {
    !truthy(&v["original_review"])
        // This independent close-up reader numbers crops, not ink::red_marks boxes.
        && v["note"] != "按原图选项表逐行核对"
        && rows(&v["materials"]).iter().any(|m| kind(m).is_some() && !rows(&m["items"]).is_empty())
}

fn verified(r: &Value) -> bool {
    [
        "paired_mark_verified",
        "margin_letter_verified",
        "margin_original_verified",
        "bottom_pair_verified",
        "frame_region_ids",
    ]
    .iter()
    .any(|key| truthy(&r[key]))
}

fn items(v: &Value) -> impl Iterator<Item = (Pos, &Value)> {
    rows(&v["materials"]).iter().enumerate().flat_map(|(m, g)| {
        rows(&g["items"])
            .iter()
            .enumerate()
            .map(move |(i, r)| ((m, i), r))
    })
}

fn touches(a: BoxRect, b: BoxRect) -> bool {
    let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0);
    let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0);
    6.0 * f64::from(dx).hypot(f64::from(dy)) <= f64::from((a[3] - a[1]).max(b[3] - b[1]))
}

fn groups(boxes: &[BoxRect]) -> Vec<(BoxRect, BTreeSet<usize>)> {
    let mut used = vec![false; boxes.len()];
    let mut result = Vec::new();
    for (first, &rect) in boxes.iter().enumerate() {
        if used[first] {
            continue;
        }
        let mut bounds = rect;
        let mut ids = BTreeSet::new();
        let mut pending = vec![first];
        used[first] = true;
        while let Some(i) = pending.pop() {
            ids.insert(i + 1);
            let b = boxes[i];
            bounds = [
                bounds[0].min(b[0]),
                bounds[1].min(b[1]),
                bounds[2].max(b[2]),
                bounds[3].max(b[3]),
            ];
            for (j, &other) in boxes.iter().enumerate() {
                if !used[j] && touches(b, other) {
                    used[j] = true;
                    pending.push(j);
                }
            }
        }
        result.push((bounds, ids));
    }
    result
}

pub(super) struct Assignment {
    material: usize,
    number: i32,
    target: Option<Pos>,
    sources: Vec<Pos>,
    ids: BTreeSet<usize>,
    correction: Option<String>,
    keep_target: bool,
}

pub(super) fn assignments(
    v: &Value,
    readings: &[Row],
    boxes: &[BoxRect],
    shapes: &[Shape],
) -> Vec<Assignment> {
    let lines = layout::lines(readings);
    let mut plans = Vec::new();
    // Saved pages may append separately inspected frame and bottom crops to the red-box IDs.
    let raw_count = boxes
        .len()
        .saturating_sub(v["reading_frame_added"].as_u64().unwrap_or(0) as usize)
        .saturating_sub(rows(&v["bottom_ink_boxes"]).len());
    for (b, group) in groups(&boxes[..raw_count]) {
        if group.len() == 1 && matches!(shapes[group.first().unwrap() - 1], Shape::Tick(..)) {
            continue;
        }
        let Some(line) = layout::owner(b, &lines) else {
            continue;
        };
        let n = line.number;
        let claims: Vec<_> = items(v)
            .filter(|(_, r)| ids(r).iter().any(|id| group.contains(id)))
            .collect();
        let same_kind = |m| kind(&v["materials"][m]) == Some(line.kind);
        let candidates: Vec<_> = items(v)
            .filter(|((m, _), r)| same_kind(*m) && number(r) == n.to_string())
            .collect();
        if claims.iter().chain(&candidates).any(|(_, r)| verified(r)) {
            continue;
        }
        let target = candidates
            .iter()
            .find(|(p, _)| claims.iter().any(|(q, _)| p == q))
            .or(candidates.first())
            .map(|(p, _)| *p);
        let keep_target = target
            .is_some_and(|p| group.is_subset(&ids(at(v, p)).into_iter().collect()))
            && claims
                .iter()
                .all(|((m, _), r)| same_kind(*m) && number(r) == n.to_string());
        if keep_target && claims.len() == 1 {
            continue;
        }
        let material = target.map(|p| p.0).or_else(|| {
            items(v)
                .find(|((m, _), r)| {
                    same_kind(*m) && number(r).parse::<i32>().is_ok_and(|k| (k - n).abs() == 1)
                })
                .map(|(p, _)| p.0)
        });
        let Some(material) = material else { continue };
        let letters: BTreeSet<_> = claims
            .iter()
            .filter(|(_, r)| r["mark"] != "对" && letter(&r["correction"]))
            .map(|(_, r)| text(&r["correction"]).to_owned())
            .collect();
        plans.push(Assignment {
            material,
            number: n,
            target,
            ids: group,
            keep_target,
            sources: claims
                .iter()
                .map(|(p, _)| *p)
                .filter(|p| Some(*p) != target)
                .collect(),
            correction: (letters.len() == 1).then(|| letters.into_iter().next().unwrap()),
        });
    }
    plans
}

pub(super) fn apply(v: &mut Value, mut plans: Vec<Assignment>) {
    // Earlier pencil/circle checks may just have independently verified a row.
    plans.retain(|p| {
        !items(v).any(|(pos, r)| {
            verified(r)
                && (p.sources.contains(&pos)
                    || ids(r).iter().any(|id| p.ids.contains(id))
                    || kind(&v["materials"][pos.0]) == kind(&v["materials"][p.material])
                        && number(r) == p.number.to_string())
        })
    });
    let mut destinations: BTreeMap<(usize, i32), Vec<Assignment>> = BTreeMap::new();
    for p in plans {
        let mut sources: BTreeSet<_> = p.sources.iter().copied().collect();
        sources.extend(
            items(v)
                .filter(|(pos, r)| {
                    Some(*pos) != p.target && ids(r).iter().any(|id| p.ids.contains(id))
                })
                .map(|(pos, _)| pos),
        );
        for pos in sources {
            let r = at_mut(v, pos);
            let remaining: Vec<_> = ids(r)
                .into_iter()
                .filter(|id| !p.ids.contains(id))
                .collect();
            if remaining.is_empty() {
                extend(
                    r,
                    &json!({"mark":"未批改","correction":"","evidence":format!("原判所用红笔在第{}题那一行",p.number)}),
                );
                remove(r, "correction_unclear");
            }
            r["ids"] = json!(remaining);
        }
        if !p.keep_target {
            destinations
                .entry((p.material, p.number))
                .or_default()
                .push(p);
        }
    }
    let mut additions = Vec::new();
    for ((m, n), group) in destinations {
        let target = group[0].target;
        let mut new_item = Value::Null;
        let r = match target {
            Some(p) => at_mut(v, p),
            None => {
                new_item = json!({"number":n.to_string(),"student":"?"});
                &mut new_item
            }
        };
        let mut assigned: BTreeSet<_> = ids(r).into_iter().collect();
        let mut letters = BTreeSet::new();
        for p in group {
            assigned.extend(p.ids);
            letters.extend(p.correction);
        }
        let correction = if letters.len() == 1 {
            letters.pop_first().unwrap()
        } else {
            String::new()
        };
        if !letter(&r["student"]) || r["student"] == correction {
            extend(r, &json!({"student":"?","original_uncertain":true}));
        }
        let unclear = correction.is_empty();
        extend(
            r,
            &json!({"mark":"错","correction":correction,"ids":assigned,"evidence":format!("红笔写在印刷第{n}题这一行")}),
        );
        if unclear {
            r["correction_unclear"] = true.into();
            if kind(&v["materials"][m]) == Some(Kind::Reading) {
                remove(v, "margin_ink_checked");
            }
        } else {
            remove(r, "correction_unclear");
        }
        if target.is_none() {
            additions.push((m, n, new_item));
        }
    }
    // Insert only after all positions from the U2 snapshot have been consumed.
    for (m, n, r) in additions {
        let rows = v["materials"][m]["items"].as_array_mut().unwrap();
        let i = rows
            .iter()
            .position(|r| number(r).parse::<i32>().is_ok_and(|k| k > n))
            .unwrap_or(rows.len());
        rows.insert(i, r);
    }
}
