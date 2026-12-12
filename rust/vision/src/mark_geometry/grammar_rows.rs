//! Recover printed grammar clues from the original, before red ink removal.
//! A page-level OCR pass can jump columns or put a detached number on the next line.
use super::*;
use crate::grade_inputs::crop;

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([1-9]\d{0,2})[.．、_]").unwrap());
static HINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[(（]\s*([a-zA-Z][a-zA-Z'-]{0,19})\s*[)）]").unwrap());
static ARTICLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(an?|the)\s+").unwrap());

fn candidate(item: &Value) -> bool {
    !truthy(&item["verified"])
        && !ids(item).is_empty()
        && !text(&item["before"]).is_empty()
        && !text(&item["after"]).is_empty()
}
pub(super) fn eligible(page: &Value) -> bool {
    !truthy(&page["original_review"])
        && rows(&page["materials"])
            .iter()
            .any(|m| m["type"] == "语法填空" && rows(&m["items"]).iter().any(candidate))
}

fn letters(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let item = items.next()?;
    items.next().is_none().then_some(item)
}
fn boxes_for_hint([x, y, r, b]: BoxRect, w: i32, height: i32) -> Option<[BoxRect; 2]> {
    let h = b - y;
    if h < 10 || r - x < h || r - x > 10 * h || x < 0 || y < 0 || r > w || b > height {
        return None;
    }
    Some([
        [
            (x - h).max(0),
            y,
            (r + 2 * h).min(w),
            (b + h / 4).min(height),
        ],
        [x, y + h / 6, (r + h).min(w), (b + h / 4).min(height)],
    ])
}
fn hint_reading(readings: &[(String, f64)], after: &str) -> Option<String> {
    let [(a, ca), (b, cb)] = readings else {
        return None;
    };
    if ca.min(*cb) < 0.76 {
        return None;
    }
    let first = unique(HINT.captures_iter(a))?;
    let second = unique(HINT.captures_iter(b))?;
    let right = letters(after);
    let follows = |line: &str, end: usize| {
        let suffix = letters(&line[end..]);
        suffix.len() >= 4 && right.starts_with(&suffix[..suffix.len().min(6)])
    };
    (first[1].eq_ignore_ascii_case(&second[1])
        && (follows(a, first.get(0)?.end()) || follows(b, second.get(0)?.end())))
    .then(|| first[1].to_string())
}

fn detached(row: &Row, lines: &[Row], before: &str, after: &str) -> Option<(String, String)> {
    let ([x, y, r, b], label, confidence) = row;
    let h = b - y;
    if h < 8
        || *confidence < 0.85
        || !letters(label).is_empty()
        || !before.ends_with(',')
        || letters(after).len() < 11
    {
        return None;
    }
    let target = letters(after);
    let (rb, body, _) = unique(lines.iter().filter(|([a, t, _, u], s, score)| {
        let key = letters(s);
        *score > 0.8
            && *a >= r - h
            && *a <= r + 2 * h
            && *t < *b
            && *u > *y
            && key.find(&target).is_some_and(|off| off <= 9)
    }))?;
    let (_, prior, _) = unique(lines.iter().filter(|([a, t, c, u], s, score)| {
        *score > 0.8
            && (a - x).abs() <= 2 * h
            && *c > rb[0]
            && *t < rb[1]
            && *u < *y
            && y - u <= 2 * h
            && s.trim_end().ends_with(before)
    }))?;
    let clause = prior.rsplit(['.', '!', '?']).next()?.trim();
    if !(3..=10).contains(&clause.split_whitespace().count())
        || !clause.starts_with(|c: char| c.is_ascii_uppercase())
        || !clause
            .chars()
            .all(|c| c.is_ascii_alphabetic() || " ,’-\'".contains(c))
    {
        return None;
    }
    // Extend only to a nearby sentence boundary. Never copy the handwriting at the left.
    let right = body
        .split_once(after)
        .and_then(|(_, tail)| tail.split_once('.'))
        .filter(|(end, _)| {
            end.len() <= 24 && end.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
        })
        .map_or_else(|| after.into(), |(end, _)| format!("{after}{end}."));
    Some((clause.into(), right))
}
fn continued_article(row: &Row, lines: &[Row], after: &str) -> Option<String> {
    if ARTICLE.is_match(after) || letters(after).len() < 10 {
        return None;
    }
    let ([x, y, r, b], _, _) = row;
    let h = b - y;
    unique(
        lines
            .iter()
            .filter_map(|([left, top, right, bottom], s, confidence)| {
                if *confidence < 0.86
                    || (left - x).abs() > h * 2
                    || *right < *r - h * 2
                    || *top <= *y
                    || *top > *b + h
                    || *bottom <= *b
                {
                    return None;
                }
                let matched = ARTICLE.captures(s)?;
                letters(&s[matched.get(0)?.end()..])
                    .starts_with(&letters(after))
                    .then(|| format!("{} {after}", &matched[1]))
            }),
    )
}

fn recover(
    item: &Value,
    lines: &[Row],
    boxes: &[BoxRect],
    size: (u32, u32),
    read: &mut impl FnMut([BoxRect; 2]) -> PhotoResult<Vec<(String, f64)>>,
) -> PhotoResult<Option<Value>> {
    let n = number(item);
    let Some(row) = unique(
        lines
            .iter()
            .filter(|(_, s, c)| *c > 0.58 && ID.captures_iter(s).any(|m| m[1] == n)),
    ) else {
        return Ok(None);
    };
    let before = text(&item["before"]);
    let after = text(&item["after"]);
    let hint = text(&item["hint"]);
    let clue = |lhs: &str, rhs: &str, word: &str, source: &str| json!({"before":lhs,"after":rhs,"hint":word,"source":source});
    if let Some((lhs, rhs)) = detached(row, lines, before, after) {
        return Ok(Some(clue(&lhs, &rhs, hint, "detached")));
    }
    let ([x, y, r, b], label, _) = row;
    let Some(mark) = unique(ID.captures_iter(label).filter(|m| m[1] == n)).and_then(|m| m.get(0))
    else {
        return Ok(None);
    };
    let prefix = letters(before);
    if prefix.len() < 5 || !letters(&label[..mark.start()]).ends_with(&prefix) {
        return Ok(None);
    }
    let suffix = &label[mark.end()..];
    let h = b - y;
    let conflict = |s: &str| {
        HINT.captures_iter(s)
            .any(|m| !hint.eq_ignore_ascii_case(&m[1]))
    };
    // The print in parentheses may occupy its own OCR box after the underline.
    // Never corroborate a different word just because the article matches.
    let adjacent_hint = |([l, t, _, u], s, c): &Row| {
        *c >= 0.8
            && *l >= r - h / 2
            && *l <= r + 3 * h
            && *t < *b
            && *u > *y
            && HINT.find(s.trim()).is_some_and(|m| m.as_str() == s.trim())
            && conflict(s)
    };
    if !hint.is_empty()
        && letters(suffix).len() <= 10
        && !conflict(suffix)
        && !lines.iter().any(adjacent_hint)
        && let Some(rhs) = continued_article(row, lines, after)
    {
        return Ok(Some(clue(before, &rhs, hint, "article")));
    }
    if !hint.is_empty() {
        return Ok(None);
    }
    let right = letters(after);
    if right.len() < 5 || !letters(suffix).contains(&right[..5]) {
        return Ok(None);
    }
    let ink = ids(item);
    let Some(bounds) = unique(
        ink.iter()
            .filter_map(|i| boxes.get(i.checked_sub(1)?))
            .filter(|[l, t, a, u]| *l >= *x && *a <= *r && *t < *b && *u > *y)
            .filter_map(|bounds| boxes_for_hint(*bounds, size.0 as i32, size.1 as i32)),
    ) else {
        return Ok(None);
    };
    let pair = read(bounds)?;
    Ok(hint_reading(&pair, after).map(|word| clue(before, after, &word, "hint")))
}

pub(super) fn verify(
    ocr: &mut PageOcr,
    page: &mut Value,
    image: &RgbImage,
    boxes: &[BoxRect],
) -> PhotoResult<()> {
    let lines = ocr.rows(image, true, true)?;
    let mut failed = None;
    for m in page["materials"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|m| m["type"] == "语法填空")
    {
        for item in m["items"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter(|i| candidate(i))
        {
            match recover(item, &lines, boxes, image.dimensions(), &mut |windows| {
                ocr.isolated_readings(&mut windows.map(|b| crop(image, b)))
            }) {
                Ok(Some(data)) => item["print_anchor"] = data,
                Ok(None) => (),
                Err(error) => failed = Some(error),
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fs_vision_043_tight_crops_require_the_same_parenthesized_hint_and_following_print() {
        let item = json!({"number":12,"before":"worked on","after":"holiday project","hint":"","ids":[1],"correction":"ignored","student":"ignored"});
        let line = (
            [15, 200, 605, 245],
            "worked on 12. xtheyholiday proj".into(),
            0.8,
        );
        let get = |a: &str, b: &str, lines: &[Row]| {
            recover(
                &item,
                lines,
                &[[172, 211, 305, 239]],
                (690, 500),
                &mut |_| Ok(vec![(a.into(), 0.93), (b.into(), 0.81)]),
            )
            .unwrap()
        };
        let found = get("x(they)holiday", "(they) holi", std::slice::from_ref(&line)).unwrap();
        assert_eq!(found["hint"], "they");
        assert!(!found.to_string().contains("ignored"));
        for (a, b) in [
            ("(they)holiday", "(we)holiday"),
            ("theyholiday", "(they)holiday"),
            ("(they)cars", "(they)car"),
        ] {
            assert!(get(a, b, std::slice::from_ref(&line)).is_none());
        }
        assert!(get("(they)holiday", "(they)holiday", &[line.clone(), line]).is_none());
    }
    #[test]
    fn fs_vision_048_article_cannot_corroborate_a_conflicting_hint() {
        let lines = vec![
            ([60, 11, 544, 51], "she planned 18. (be)".into(), 0.96),
            (
                [22, 42, 596, 83],
                "an artist in town next year".into(),
                0.98,
            ),
        ];
        let recover_hint = |hint: &str| {
            recover(
                &json!({"number":18,"before":"she planned","after":"artist in town","hint":hint}),
                &lines,
                &[],
                (680, 200),
                &mut |_| panic!("unneeded OCR"),
            )
            .unwrap()
        };
        assert!(recover_hint("have").is_none());
        assert_eq!(recover_hint("be").unwrap()["after"], "an artist in town");
        let mut separate = lines;
        separate[0].1 = "she planned 18.".into();
        separate.push(([548, 25, 605, 50], "(be)".into(), 0.97));
        for (hint, ok) in [("have", false), ("be", true)] {
            let item =
                json!({"number":18,"before":"she planned","after":"artist in town","hint":hint});
            assert_eq!(
                recover(&item, &separate, &[], (680, 200), &mut |_| panic!(
                    "unneeded OCR"
                ))
                .unwrap()
                .is_some(),
                ok
            );
        }
    }
    #[test]
    fn fs_vision_044_detached_number_and_article_require_same_column() {
        let n = ([80, 190, 113, 207], "42.".into(), 0.99);
        let mut lines = vec![
            (
                [80, 132, 595, 179],
                "A long wait. Turn the handle,".into(),
                0.97,
            ),
            (
                [122, 163, 601, 205],
                "XXthe door will open. Later it closed".into(),
                0.95,
            ),
        ];
        assert_eq!(
            detached(&n, &lines, "handle,", "the door will open"),
            Some(("Turn the handle,".into(), "the door will open.".into()))
        );
        lines[0].0[0] = 703;
        assert!(detached(&n, &lines, "handle,", "the door will open").is_none());
        let row = ([60, 11, 544, 51], "in order 18. (be)".into(), 0.96);
        let mut next = (
            [22, 42, 596, 83],
            "an artist in town next year".into(),
            0.98,
        );
        assert_eq!(
            continued_article(&row, &[next.clone()], "artist in town").as_deref(),
            Some("an artist in town")
        );
        next.0[0] = 676;
        assert!(continued_article(&row, &[next], "artist in town").is_none());
    }
}
