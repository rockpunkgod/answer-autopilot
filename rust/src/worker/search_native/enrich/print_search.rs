//! Use spatial OCR views for edition lookup only. All bindings are still
//! made against the original, in its original order.
use super::{items, matching, provider, text};
use answer_vision::{detector::PageOcr, paper};
use serde_json::Value;

// A second reading may locate an edition, but not change the student's
// printed labels. Require several independent exact spans on the original
// as well as a normal full match on the image-derived search view.
fn corroborates(raw: &str, candidate: &Value) -> bool {
    use crate::cursor::fingerprint::{matching_block_sizes, text_key};
    let original = text_key(raw);
    let body = text_key(text(candidate, "text"));
    if original.len() > 24000 || body.len() > 24000 {
        return false;
    }
    let blocks = matching_block_sizes(&original, &body, false);
    let spans = blocks
        .iter()
        .copied()
        .filter(|&n| n >= 20)
        .collect::<Vec<_>>();
    spans.len() >= 3 && spans.iter().sum::<usize>() >= 240 && spans.iter().any(|&n| n >= 40)
}

// This evidence cannot authorize an answer key. Select only the student's
// own bytes. In particular, a gap in a candidate is never filled in.
fn exact_spans(raw: &str, source: &str) -> Vec<(usize, String)> {
    use super::super::matching::aligned_blocks;
    fn keyed(s: &str) -> (String, Vec<usize>) {
        let mut key = String::new();
        let mut offsets = Vec::new();
        for (i, c) in s.char_indices() {
            if c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c) {
                key.push(c.to_ascii_lowercase());
                offsets.push(i);
            }
        }
        (key, offsets)
    }
    if raw.len() > 24000 || source.len() > 24000 {
        return Vec::new();
    }
    let (a, offsets) = keyed(raw);
    let (b, _) = keyed(source);
    let mut spans = Vec::new();
    for (start, _, n) in aligned_blocks(&a, &b) {
        if n < 30 {
            continue;
        }
        let i = offsets[start];
        let j = offsets[start + n - 1];
        let end = j + raw[j..].chars().next().unwrap().len_utf8();
        let chunk = &raw[i..end];
        let letters = chunk.bytes().filter(u8::is_ascii_alphabetic).count();
        if letters < 28 || chunk.contains('\u{fffd}') {
            continue;
        }
        spans.push((letters, chunk.to_owned()));
    }
    spans
}

// An edition may contain a page that was never photographed. Only use
// portions independently visible on both sides of a substantial gap.
fn separated_fragments(raw: &str, candidate: &Value) -> bool {
    let mut unique = std::collections::HashSet::new();
    let mut count = 0;
    for (letters, fragment) in exact_spans(raw, text(candidate, "passage")) {
        // Count all verified printed characters (including bilingual lines
        // and question numbers). Each span must contain 100 English letters.
        let normalized = crate::cursor::fingerprint::text_key(&fragment);
        let printed = normalized.chars().count();
        if letters >= 100 && unique.insert(normalized) {
            count += printed;
        }
    }
    unique.len() >= 2 && count >= 250
}

pub(super) fn observed_excerpt(raw: &str, candidate: &Value) -> String {
    let mut spans = exact_spans(raw, text(candidate, "passage"));
    if spans.is_empty() {
        // An options-only page may have no passage at all. Extract from the
        // original, never copy the candidate's stem or a substituted option.
        spans = exact_spans(raw, text(candidate, "text"));
    }
    spans
        .into_iter()
        .map(|(_, s)| s)
        .collect::<Vec<_>>()
        .join("\n[…]\n")
}

// A page can end one reading and begin another. A strong hit on one
// passage must not hide several independent stretches of the other. Do
// not grant a second key on that basis, even if it is the same exam.
pub(super) fn other_passages(raw: &str, candidates: &[Value], hits: &[Value]) -> Vec<Value> {
    use crate::cursor::fingerprint::text_key;
    if hits.is_empty()
        || candidates.len() <= hits.len()
        || raw.len() > 24_000
        || candidates.len() > 12
    {
        return vec![];
    }
    let matched = |c: &Value| hits.iter().any(|h| h["candidate_id"] == c["hint_id"]);
    let mut used = candidates
        .iter()
        .filter(|c| matched(c))
        .map(|c| text_key(text(c, "text")))
        .collect::<Vec<_>>();
    if used.is_empty() {
        return vec![];
    }
    let mut additions = vec![];
    for c in candidates.iter().filter(|c| !matched(c)) {
        let passage = text(c, "passage");
        if passage.len() < 250 || passage.len() > 24_000 || text(c, "hint_id").is_empty() {
            continue;
        }
        let mut unique = std::collections::HashSet::new();
        let mut total = 0;
        let mut longest = 0;
        for (letters, fragment) in exact_spans(raw, passage) {
            if letters < 36 {
                continue;
            }
            let key = text_key(&fragment);
            if used.iter().any(|prev| prev.contains(&key)) || !unique.insert(key) {
                continue;
            }
            total += letters;
            longest = longest.max(letters);
        }
        if unique.len() >= 4 && longest >= 60 && total >= 250 {
            used.push(text_key(passage));
            additions.push(serde_json::json!({"candidate_id":c["hint_id"],"fragment_only":true}));
        }
    }
    additions
}

fn on_view(raw: &str, candidates: &[Value], view: &str) -> (Vec<Value>, usize) {
    if view == raw || view.len() > 40000 || view.contains('\u{fffd}') {
        return (vec![], 0);
    }
    matching::confirm(view, candidates)
}

pub(super) fn locate_print(
    ocr: &mut PageOcr,
    bytes: &[u8],
    raw: &str,
    candidates: &[Value],
    longest: usize,
) -> Option<(Vec<Value>, usize)> {
    if longest < 40 || raw.is_empty() || raw.len() > 40000 || candidates.is_empty() {
        return None;
    }
    if !super::local_print::supported(bytes) {
        return None;
    }
    let eligible = candidates
        .iter()
        .filter(|c| corroborates(raw, c))
        .cloned()
        .collect::<Vec<_>>();
    if eligible.is_empty() {
        return None;
    }
    let check = |s: &str| {
        let (found, run) = on_view(raw, &eligible, s);
        (!found.is_empty()).then_some((found, run))
    };
    let views = paper::search_views(ocr, bytes, raw).ok()?;
    views
        .iter()
        .find_map(|s| check(s))
        .or_else(|| check(&paper::tight_search_view(ocr, bytes).ok()??))
        .or_else(|| {
            let fragments = eligible
                .iter()
                .filter(|c| separated_fragments(raw, c))
                .map(|c| serde_json::json!({"candidate_id":c["hint_id"],"fragment_only":true}))
                .collect::<Vec<_>>();
            (!fragments.is_empty()).then_some((fragments, longest))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn fs_vision_077_the_second_passage_does_not_hide_the_first_or_supply_a_key() {
        let lines = [
            "The children returned to the market on the final morning of the festival to collect their books.",
            "Their parents helped several families carry the wooden boxes over a narrow bridge.",
            "Every summer people travelled to the village school to tell stories about the local rivers.",
            "On Friday a teacher presented a short film about wild animals living in the valley.",
        ];
        let first = lines.join("\n");
        let second = "An inventor imagined an engine running on electricity and designed a prototype for the local farmers. A mechanic at the railway station helped him to find the necessary parts before the busy season.";
        let raw = format!("{}\n{second}", lines.join("\n[other column]\n"));
        let candidates = [
            json!({"hint_id":"second","passage":second,"text":second}),
            json!({"hint_id":"first","passage":first,"text":first}),
            json!({"hint_id":"reprint","passage":first,"text":first}),
        ];
        let hits = [json!({"candidate_id":"second"})];
        assert_eq!(
            other_passages(&raw, &candidates, &hits),
            [json!({"candidate_id":"first","fragment_only":true})]
        );
        assert!(other_passages(&raw, &candidates, &[]).is_empty());
        assert!(other_passages(second, &candidates, &hits).is_empty());
        assert!(other_passages(&lines[..3].join(" [other] "), &candidates, &hits).is_empty());
    }

    #[test]
    fn fs_vision_075_only_return_observed_text_across_a_page_gap() {
        let a = "The volunteers helped their neighbours build a reading room near the school. They moved the shelves away from the windows to protect the new books.";
        let b = "Later that spring everyone received a letter from the teacher inviting them to an exhibition. Many families visited the library to see the pictures of their town.";
        let omitted = "A paragraph was added to this edition. It says the new library had closed and none of the pupils could return to the earlier reading room.";
        let raw = format!("First part. {a}\n{b} End.");
        let full = format!("{a} {omitted} {b}");
        let candidate = json!({"passage":full,"text":full,"hint_id":"local"});
        assert!(passage_gap(&raw, &candidate));
        assert!(separated_fragments(&raw, &candidate));
        assert!(!separated_fragments(a, &candidate));
        let excerpt = observed_excerpt(&raw, &candidate);
        assert!(excerpt.contains("volunteers"));
        assert!(excerpt.contains("exhibition"));
        assert!(excerpt.contains("\n[…]\n"));
        assert!(!excerpt.contains("pupils"));
        assert!(!passage_gap(&full, &candidate));
        let positive = a.replace("They moved", "They did move");
        let negative = positive.replace("did move", "did not move");
        assert!(passage_gap(&positive, &json!({"passage":negative})));
        assert!(passage_gap(&negative, &json!({"passage":positive})));
        let positive = format!("{a} The library did close.");
        let negative = format!("{a} The library did not close.");
        assert!(passage_gap(&positive, &json!({"passage":negative})));
        assert!(passage_gap(&negative, &json!({"passage":positive})));
        let first = "4. What is the main idea?\nA. They are now here.\nB. Buy books.\nC. Share stories.\nD. Do homework.";
        let second = "8. What is the main idea?\nA. Walk home.\nB. Sell books.\nC. Visit school.\nD. Open the door.";
        let original = format!("{a}\n{first}\n{second}");
        let candidate = provider::projection::structure(&original);
        assert_eq!(items(&candidate["questions"]).len(), 2);
        assert!(!option_conflict(&candidate, &original));
        assert!(!option_conflict(
            &candidate,
            &format!("{a}\n{second}\n{first}")
        ));
        assert!(option_conflict(
            &candidate,
            &original.replace("now here", "nowhere")
        ));
        let short = b.replace(" of their town", "");
        let few = json!({"passage":format!("{a} {omitted} {short}")});
        assert!(!separated_fragments(&format!("{a} {short}"), &few));
        let repeated = format!("{a}\n{a}");
        let repeated_candidate = json!({"passage":format!("{a} {omitted} {a}")});
        assert!(!separated_fragments(&repeated, &repeated_candidate));
        let duplicate =
            json!({"anchors":{"4":{"number":"4","labels":{"A":"A","B":"A","C":"C","D":"D"}}}});
        let options = json!({"questions":[{"number":"4","options":{"A":"One","B":"Two","C":"Three","D":"Four"}}]});
        assert!(!exact_labels(&options, &duplicate));
        assert!(label_conflict(&options, &duplicate));
    }
}

// Same passage and stem do not prove the options are the same edition.
// Reordering is valid, substituting a different option is not.
pub(super) fn option_conflict(candidate: &Value, raw: &str) -> bool {
    use crate::cursor::fingerprint::text_key;
    let source = items(&candidate["questions"]);
    if source.is_empty() {
        return false;
    }
    let photo = provider::projection::structure(raw);
    let options = |q: &Value| {
        let mut labels = q["options"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
            .filter_map(Value::as_str)
            .map(|v| {
                v.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
            })
            .collect::<Vec<_>>();
        labels.sort();
        labels
    };
    // Several passages may repeat a generic stem. Match the option sets
    // one-to-one before declaring a conflict. Keep actual word boundaries.
    let mut used = std::collections::HashSet::new();
    let printed = items(&photo["questions"]);
    for p in printed {
        let stem = text_key(text(p, "stem"));
        if stem.len() < 8 {
            continue;
        }
        let expected = options(p);
        let mut same_stem = false;
        let mut found = false;
        for (index, q) in source.iter().enumerate() {
            if text_key(text(q, "stem")) != stem {
                continue;
            }
            same_stem = true;
            if expected == options(q) && used.insert(index) {
                found = true;
                break;
            }
        }
        if same_stem && !found {
            return true;
        }
    }
    false
}

// Preserve valid reorderings but never map a four-choice paper onto E–G.
// When only a subset was read, each observed letter must still belong to
// this question, exactly once. Full coverage is required for layout matches.
fn mapped_labels(question: &Value, aligned: &Value, complete: bool) -> bool {
    let number = match &question["number"] {
        Value::String(n) => n.to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return !complete,
    };
    let anchor = &aligned["anchors"][&number];
    let Some(labels) = anchor["labels"].as_object() else {
        return !complete;
    };
    let Some(expected) = question["options"].as_object() else {
        return false;
    };
    let mut used = std::collections::HashSet::new();
    if complete
        && (number.is_empty()
            || !anchor["number"].is_string()
            || labels.len() != expected.len()
            || !matches!(expected.len(), 4 | 7))
    {
        return false;
    }
    let valid = |k: &str| {
        k.len() == 1
            && "ABCDEFG"
                .get(..expected.len())
                .is_some_and(|v| v.contains(k))
            && expected.contains_key(k)
    };
    labels.iter().all(|(key, val)| {
        valid(key)
            && val
                .as_str()
                .is_some_and(|letter| valid(letter) && used.insert(letter))
    })
}
pub(super) fn label_conflict(candidate: &Value, aligned: &Value) -> bool {
    items(&candidate["questions"])
        .iter()
        .any(|q| !mapped_labels(q, aligned, false))
}
pub(super) fn exact_labels(candidate: &Value, aligned: &Value) -> bool {
    let questions = items(&candidate["questions"]);
    !questions.is_empty() && questions.iter().all(|q| mapped_labels(q, aligned, true))
}

// A high contiguous match on either side of a missing paragraph is not
// permission to import the unseen middle of another edition. Restrict this
// comparison to the body, so option permutations remain legitimate.
pub(super) fn passage_gap(raw: &str, candidate: &Value) -> bool {
    use crate::cursor::fingerprint::text_key;
    let passage = text(candidate, "passage");
    if passage.is_empty() {
        return false;
    }
    if raw.len() > 40_000 || passage.len() > 40_000 {
        return true;
    }
    let observed = text_key(raw);
    let expected = text_key(passage);
    if observed.contains(&expected) {
        return false;
    }
    let mut last: Option<(usize, usize)> = None;
    let change = |key: &str, a: usize, b: usize| -> bool {
        if b.saturating_sub(a) > 10 || b == a {
            return false;
        }
        matches!(
            key.chars().skip(a).take(b - a).collect::<String>().as_str(),
            "not"
                | "no"
                | "cannot"
                | "never"
                | "without"
                | "except"
                | "neither"
                | "none"
                | "不"
                | "非"
                | "无"
                | "未"
        )
    };
    let mut last_short: Option<(usize, usize, usize)> = None;
    let mut covered = 0;
    for (i, j, n) in matching::aligned_blocks(&observed, &expected) {
        if n >= 3 {
            // At either edge of the passage there can be just a short word
            // on one side of a lost negation, e.g. "did [not] close."
            if let Some((a, b, prev)) = last_short
                && n.max(prev) >= 24
                && (change(&expected, b, j) || change(&observed, a, i))
            {
                return true;
            }
            last_short = Some((i + n, j + n, n));
        }
        if n < 24 {
            if n >= 6 {
                covered += n
            }
            continue;
        }
        if let Some((a, b)) = last {
            let left = i - a;
            let right = j - b;
            if left.abs_diff(right) >= 80
                || left.min(right).saturating_sub(covered) >= 100
                || change(&expected, b, j)
                || change(&observed, a, i)
            {
                return true;
            }
        }
        covered = 0;
        last = Some((i + n, j + n));
    }
    false
}
