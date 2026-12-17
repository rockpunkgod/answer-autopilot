//! Corrections beside neighbouring cloze rows can touch and become one red box.
//! Its middle lies between the rows, so no single row owns it. A grade on a row
//! the ink never reaches is then certainly misplaced (AA-182): return the ink to
//! the rows it crosses. The letter stays unread for the row-local margin check.
use super::*;

fn middle(b: BoxRect) -> i32 {
    (b[1] + b[3]) / 2
}

/// Consecutive cloze rows holding most of a row's height of this mark's ink.
fn crossed(mark: BoxRect, lines: &[layout::Line], mask: &GrayImage) -> Vec<i32> {
    let mut table: Vec<_> = lines
        .iter()
        .filter(|l| {
            let h = l.rect[3] - l.rect[1];
            l.kind == Kind::Cloze
                && (mark[0] - l.rect[0]).abs() <= 3 * h / 2
                && mark[2] <= l.rect[2]
        })
        .collect();
    table.sort_unstable_by_key(|l| middle(l.rect));
    let mut pitches: Vec<_> = table
        .windows(2)
        .filter(|p| p[1].number == p[0].number + 1)
        .map(|p| f64::from(middle(p[1].rect) - middle(p[0].rect)))
        .collect();
    if pitches.is_empty() {
        return Vec::new();
    }
    let pitch = percentile(&mut pitches, 0.5) as i32;
    if pitch < 12 || mark[3] - mark[1] > 4 * pitch {
        return Vec::new();
    }
    let hits: Vec<_> = table
        .iter()
        .filter(|l| {
            let y = middle(l.rect);
            let band = [
                mark[0],
                mark[1].max(y - pitch / 2),
                mark[2],
                mark[3].min(y + (pitch + 1) / 2),
            ];
            band[1] < band[3]
                && pixels::extent(mask, band).is_some_and(|b| 5 * (b[3] - b[1]) >= 3 * pitch)
        })
        .collect();
    let (Some(first), Some(last)) = (hits.first(), hits.last()) else {
        return Vec::new();
    };
    // Ink beyond these rows may belong to a row whose number OCR missed.
    if hits.len() < 2
        || hits.windows(2).any(|p| p[1].number != p[0].number + 1)
        || mark[1] < middle(first.rect) - pitch
        || mark[3] > middle(last.rect) + 5 * pitch / 4
    {
        return Vec::new();
    }
    hits.iter().map(|l| l.number).collect()
}

pub(in crate::mark_geometry) fn apply(
    v: &mut Value,
    readings: &[Row],
    boxes: &[BoxRect],
    shapes: &[Shape],
    mask: &GrayImage,
) {
    let raw_count = boxes
        .len()
        .saturating_sub(v["reading_frame_added"].as_u64().unwrap_or(0) as usize)
        .saturating_sub(rows(&v["bottom_ink_boxes"]).len());
    if items(v).any(|(_, r)| ids(r).iter().any(|&id| id > boxes.len())) {
        return;
    }
    let lines = layout::lines(readings);
    let marks = groups(&boxes[..raw_count]);
    for (mark, group) in &marks {
        if group
            .iter()
            .any(|id| !matches!(shapes[id - 1], Shape::Other))
            || annotation_run(*mark, &marks)
            || layout::owner(*mark, &lines, readings).is_some()
        {
            continue;
        }
        let numbers = crossed(*mark, &lines, mask);
        if numbers.is_empty() {
            continue;
        }
        let claims: Vec<_> = items(v)
            .filter(|(_, r)| ids(r).iter().any(|id| group.contains(id)))
            .collect();
        let Some(&((material, _), _)) = claims.first() else {
            continue;
        };
        if choice_kind(&v["materials"][material]) != Some(Kind::Cloze)
            || claims
                .iter()
                .any(|((m, _), r)| *m != material || verified(r) || !choice(&r["correction"]) || r["mark"] == "对")
        {
            continue;
        }
        let crosses = |r: &Value| {
            number(r)
                .parse::<i32>()
                .is_ok_and(|n| numbers.contains(&n))
        };
        let strays: Vec<_> = claims
            .iter()
            .filter(|(_, r)| !crosses(r))
            .map(|(p, _)| *p)
            .collect();
        // The choice itself may be misread (a handwritten A as P); only the red
        // letter has to be an option. Without a misplaced grade the existing
        // reading is not contradicted.
        if !strays.iter().any(|&p| at(v, p)["mark"] == "错") {
            continue;
        }
        let targets: Vec<_> = items(v)
            .filter(|((m, _), r)| *m == material && crosses(r))
            .map(|(p, _)| p)
            .collect();
        if targets.len() != numbers.len() || targets.iter().any(|&p| !choice(&at(v, p)["correction"])) {
            continue;
        }
        let place = numbers
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join("、");
        for p in strays {
            let r = at_mut(v, p);
            let remaining: Vec<_> = ids(r)
                .into_iter()
                .filter(|id| !group.contains(id))
                .collect();
            if remaining.is_empty() {
                extend(
                    r,
                    &json!({"mark":"未批改","correction":"","evidence":format!("原判所用红笔在第{place}题那几行")}),
                );
                remove(r, "correction_unclear");
            }
            r["ids"] = json!(remaining);
        }
        for p in targets {
            let r = at_mut(v, p);
            if verified(r) || r["mark"] == "错" {
                continue;
            }
            let assigned: BTreeSet<_> = ids(r).into_iter().chain(group.iter().copied()).collect();
            if !letter(&r["student"]) {
                extend(r, &json!({"student":"?","original_uncertain":true}));
            }
            extend(
                r,
                &json!({"mark":"错","correction":"","ids":assigned,"correction_unclear":true,
                    "evidence":format!("红笔跨印刷第{place}题这几行")}),
            );
            remove(v, "cloze_margin_checked");
        }
    }
}
