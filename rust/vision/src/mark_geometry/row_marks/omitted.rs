//! The page reader can leave out a whole passage. A red letter beside one of
//! its printed questions then has no row to move to, and a corrected question
//! silently disappears (AA-187). The printed line still names the question, so
//! list it as wrong with its letter left for the close-up reading.
use super::*;

/// A choice question prints lettered options under its stem. Fill-in lines and
/// essay prompts can look like a numbered stem too. Any two letters will do:
/// handwriting often covers one of them.
fn has_options(stem: BoxRect, readings: &[Row]) -> bool {
    let h = stem[3] - stem[1];
    let letters: BTreeSet<_> = readings
        .iter()
        .filter(|(b, s, _)| {
            OPTION.is_match(s.trim_start())
                && b[1] > stem[1] + h / 3
                && b[1] < stem[3] + 6 * h
                && (b[0] - stem[0]).abs() <= 4 * h
        })
        .filter_map(|(_, s, _)| s.trim_start().chars().next())
        .collect();
    letters.len() >= 2
}

pub(in crate::mark_geometry) fn apply(
    v: &mut Value,
    readings: &[Row],
    boxes: &[BoxRect],
    shapes: &[Shape],
) {
    if truthy(&v["original_review"]) || !rows(&v["bottom_ink_boxes"]).is_empty() {
        return;
    }
    let raw_count = boxes
        .len()
        .saturating_sub(v["reading_frame_added"].as_u64().unwrap_or(0) as usize);
    let lines = layout::lines(readings);
    let marks = groups(&boxes[..raw_count]);
    let mut found: BTreeMap<(bool, i32), BTreeSet<usize>> = BTreeMap::new();
    for (mark, group) in &marks {
        if group
            .iter()
            .any(|id| !matches!(shapes[id - 1], Shape::Other))
            || annotation_run(*mark, &marks)
            || items(v).any(|(_, r)| ids(r).iter().any(|id| group.contains(id)))
        {
            continue;
        }
        let Some(line) = layout::owner(*mark, &lines, readings) else {
            continue;
        };
        // A number listed anywhere on the page belongs to the ordinary checks.
        if line.kind == Kind::Reading && !has_options(line.rect, readings)
            || items(v).any(|(_, r)| number(r) == line.number.to_string()) {
            continue;
        }
        found
            .entry((line.kind == Kind::Cloze, line.number))
            .or_default()
            .extend(group);
    }
    for cloze in [false, true] {
        let items: Vec<_> = found
            .iter()
            .filter(|((c, _), _)| *c == cloze)
            .map(|((_, n), ids)| {
                json!({"number":n.to_string(),"student":"?","original_uncertain":true,"mark":"错",
                    "correction":"","correction_unclear":true,"ids":ids,
                    "evidence":format!("红笔写在印刷第{n}题这一行，看图时漏列了这题")})
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        // A page with one cloze table stays one table: later checks rely on it.
        let tables: Vec<_> = rows(&v["materials"])
            .iter()
            .enumerate()
            .filter(|(_, m)| cloze && kind(m) == Some(Kind::Cloze))
            .map(|(i, _)| i)
            .collect();
        if let [only] = tables.as_slice() {
            if let Some(listed) = v["materials"][*only]["items"].as_array_mut() {
                listed.extend(items);
                listed.sort_by_key(|r| number(r).parse::<i32>().unwrap_or(i32::MAX));
            }
            remove(v, "cloze_margin_checked");
            continue;
        }
        let names: Vec<_> = items.iter().map(number).collect();
        let material = json!({"material":format!("第{}题所在的一篇", names.join("、")),
            "type":if cloze {"完形填空"} else {"阅读理解"},"items":items});
        if let Some(materials) = v["materials"].as_array_mut() {
            materials.push(material);
            remove(v, if cloze { "cloze_margin_checked" } else { "margin_ink_checked" });
        }
    }
}
