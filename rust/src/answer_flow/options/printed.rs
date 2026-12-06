//! Compare each quoted choice with the option rows and surrounding text on the selected pages.
use super::{Choice, Issue};
use crate::{
    answer_flow::{evidence, rx},
    cursor::fingerprint::similar,
    planning::gap,
};
use std::collections::HashSet;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

pub(super) fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}
fn fuzzy_prefix(quoted: &[String], printed: &[String]) -> bool {
    !quoted.is_empty()
        && printed.len() >= quoted.len()
        && quoted
            .iter()
            .zip(printed)
            .all(|(x, y)| x == y || x.len().min(y.len()) >= 5 && similar(x, y) >= 0.84)
}
fn fuzzy_contains(q: &[String], text: &str) -> bool {
    !q.is_empty() && words(text).windows(q.len()).any(|w| fuzzy_prefix(q, w))
}
fn slice_after(s: &str, pos: usize, n: usize) -> &str {
    let tail = &s[pos..];
    &tail[..tail.char_indices().nth(n).map_or(tail.len(), |p| p.0)]
}
fn reading_conflict(q: &[String], letter: &str, pages: &[String]) -> bool {
    let label = rx(r"(?<![A-Za-z])([A-G])[.．、]\s*");
    if pages.iter().any(|p| {
        label.captures_iter(p).flatten().any(|c| {
            &c[1] == letter && fuzzy_prefix(q, &words(slice_after(p, c.get(0).unwrap().end(), 130)))
        })
    }) {
        return false;
    }
    for p in pages {
        for run in p.lines().collect::<Vec<_>>().windows(4) {
            if !fuzzy_prefix(q, &words(run[0])) {
                continue;
            }
            let mut claimed = None;
            let complete = run[1..]
                .iter()
                .zip(["B", "C", "D"])
                .all(|(line, expected)| {
                    let marks = label.captures_iter(line).flatten().collect::<Vec<_>>();
                    let [m] = marks.as_slice() else { return false };
                    if &m[1] != expected {
                        return false;
                    }
                    if expected == letter {
                        claimed = Some(words(&line[m.get(0).unwrap().end()..]));
                    }
                    true
                });
            if complete && claimed.is_some_and(|w| w.len() >= 3 && !fuzzy_prefix(&q[..3], &w)) {
                return true;
            }
        }
    }
    false
}
pub(super) fn banks_and_passage(choices: &[Choice], pages: &[String], kind: &str) -> Vec<Issue> {
    let banks = if kind == "七选五" {
        pages
            .iter()
            .flat_map(|p| {
                gap::banks(p)
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |b| (b.options, &p[..b.start]))
            })
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    let blanks = rx(r"(?<![\w.])\d{1,2}(?=\s|_)\s*(?:_{1,12}\s*)?");
    let mut out = vec![];
    for c in choices {
        let q = words(&c.2);
        if c.1.is_empty() || q.len() < 3 {
            continue;
        }
        let slot = (c.1.as_bytes()[0] - b'A') as usize;
        let why = match kind {
            "七选五" if !banks.is_empty() => {
                if banks
                    .iter()
                    .any(|(b, _)| b.get(slot).is_some_and(|opt| fuzzy_contains(&q, opt)))
                {
                    continue;
                }
                if banks.iter().all(|(b, _)| {
                    b.iter()
                        .enumerate()
                        .any(|(k, v)| k != slot && fuzzy_prefix(&q, &words(v)))
                }) {
                    "letter"
                } else if q.len() >= 4 && banks.iter().all(|(_, text)| fuzzy_contains(&q, text)) {
                    "passage_text"
                } else {
                    continue;
                }
            }
            "七选五"
                if q.len() >= 4
                    && pages.iter().any(|p| {
                        blanks
                            .find_iter(p)
                            .flatten()
                            .any(|m| fuzzy_prefix(&q, &words(slice_after(p, m.end(), 100))))
                    }) =>
            {
                "gap_bank_unverified"
            }
            "阅读理解" if q.len() >= 4 && reading_conflict(&q, &c.1, pages) => "letter",
            _ => continue,
        };
        out.push(Issue::new(c, why));
    }
    out
}
pub(super) fn page_quotes(choices: &[Choice], pages: &[String]) -> Vec<Issue> {
    let flat = pages
        .iter()
        .flat_map(|p| p.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .nfkd()
        .filter(|c| canonical_combining_class(*c) == 0)
        .collect::<String>();
    if flat.trim().is_empty() {
        return vec![];
    }
    // The page's letters with everything between them dropped, and where its words begin and
    // end in that run. OCR sometimes prints two words as one ("Achievingmore"); a quote is
    // still on the page when its letters run on there from the start of a word to the end of one.
    let mut letters = String::new();
    let (mut starts, mut ends) = (HashSet::new(), HashSet::new());
    for word in flat
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
    {
        starts.insert(letters.len());
        letters.push_str(&word.to_ascii_lowercase());
        ends.insert(letters.len());
    }
    let mut vocabulary = HashSet::new();
    for word in flat
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
    {
        vocabulary.insert(word.to_ascii_lowercase());
        if word.len() >= 3
            && matches!(word.as_bytes()[0], b'A'..=b'G')
            && word.as_bytes()[1..].iter().all(u8::is_ascii_lowercase)
        {
            vocabulary.insert(word[1..].to_owned());
        }
    }
    let rows = evidence::printed_rows(pages)
        .into_iter()
        .flat_map(|row| {
            let n = row["number"].as_str().unwrap_or_default().to_owned();
            row["options"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (n.clone(), k.clone(), words(v.as_str().unwrap_or_default())))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let label = rx(r"([A-G])\s*[.．、]\s*\z|(?<![A-Za-z])([A-G])\s+\z");
    let mut out = vec![];
    for c in choices {
        let q = words(&c.2);
        let significant = q.iter().filter(|t| t.len() >= 3).collect::<Vec<_>>();
        if significant.is_empty() {
            continue;
        }
        let own = rows
            .iter()
            .filter(|(n, l, _)| n == &c.0 && l == &c.1)
            .collect::<Vec<_>>();
        if !own.is_empty() && !own.iter().any(|r| r.2.starts_with(&q)) {
            let elsewhere = rows
                .iter()
                .filter(|(_, _, w)| w.starts_with(&q))
                .collect::<Vec<_>>();
            if !elsewhere.is_empty() {
                out.push(Issue::new(
                    c,
                    if elsewhere.iter().any(|r| r.0 == c.0) {
                        "letter"
                    } else {
                        "other_question"
                    },
                ));
                continue;
            }
        }
        let run_on = if significant.iter().any(|&t| {
            !vocabulary.contains(t)
                && !(t.len() >= 5
                    && vocabulary
                        .iter()
                        .any(|w| w.len().abs_diff(t.len()) <= 2 && similar(t, w) >= 0.8))
        }) {
            let run = q.concat();
            if run.len() < 8
                || !letters
                    .match_indices(&run)
                    .any(|(at, _)| starts.contains(&at) && ends.contains(&(at + run.len())))
            {
                out.push(Issue::new(c, "absent"));
                continue;
            }
            true
        } else {
            false
        };
        // The letter printed before the quote is checked either way.
        let between = if run_on { "[^A-Za-z]*" } else { "[^A-Za-z]+" };
        let quoted = rx(&format!(r"(?i)(?<![A-Za-z]){}", q.join(between)));
        let mut labels = HashSet::new();
        for m in quoted.find_iter(&flat).flatten() {
            let before = &flat[..m.start()];
            let tail = &before[before.char_indices().rev().nth(3).map_or(0, |p| p.0)..];
            if let Ok(Some(caps)) = label.captures(tail) {
                labels.insert(caps.get(1).or(caps.get(2)).unwrap().as_str().to_owned());
            }
        }
        if !labels.is_empty() && !labels.contains(&c.1) {
            out.push(Issue::new(c, "letter"));
        }
    }
    out
}
