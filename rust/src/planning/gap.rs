//! Read the section boundaries and common A–G bank printed on the student's own pages.
use super::{items, paper_section, s};
use fancy_regex::Regex as Fancy;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"七选五(?:阅读)?|选项中有两项为多余选项[。.]?").unwrap());
static LETTER_START: LazyLock<Fancy> =
    LazyLock::new(|| Fancy::new(r"(?m)^([A-G]) (?=[A-Z][a-z])").unwrap());
static LABEL: LazyLock<Fancy> =
    LazyLock::new(|| Fancy::new(r"(?<![A-Za-z])([A-G])[.．、]\s*").unwrap());
static SENTENCE_BREAK: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"(?<=[.!?。])\s|\n\s*第[一二三四五六七八九]|\n\s*\d+[.、]").unwrap()
});
static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[.!?]["”’]?\z"#).unwrap());
static NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n\s*(?:第[一二三四五六七八九]|[ⅠⅡⅢⅣⅤⅥ]+[.．]|\d+[.、]\s)").unwrap()
});
static CHINESE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\u4e00-\u9fff]").unwrap());
static BAD_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z]\d|\d[A-Za-z]|\s\d{1,2}\s|[a-z][.][A-Za-z]").unwrap());
static BAD_OPTION: LazyLock<Fancy> =
    LazyLock::new(|| Fancy::new(r"[\u4e00-\u9fff]|\d\s*[_＿]|(?<!\w)_{2}").unwrap());
static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zA-Z]+").unwrap());
static DIGIT_LINE: LazyLock<Fancy> =
    LazyLock::new(|| Fancy::new(r"(?m)^([1-9]\d?)(?=[A-Z][a-z])").unwrap());
static RULE: LazyLock<Fancy> = LazyLock::new(|| Fancy::new(r"[_＿]+(?=[1-9]\d?\b)").unwrap());
static MARK: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"(?<![\w./])([1-9]\d?)(?:[.．](?=\s)|(?=\s|[_＿])|(?=[A-G]\b))[ \t]*[_＿]*[ \t]*")
        .unwrap()
});
static FOOTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n\s*[-—−]\s*(\d{1,3})\s*[-—−]\s*\z").unwrap());

fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn words(s: &str) -> Vec<String> {
    WORDS
        .find_iter(s)
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect()
}
#[derive(Debug, Clone)]
pub(crate) struct Bank {
    pub start: usize,
    ranges: Vec<(usize, usize)>,
    pub options: Vec<String>,
}
pub(crate) fn banks(text: &str) -> Result<Vec<Bank>, String> {
    let marks = LABEL
        .captures_iter(text)
        .map(|r| {
            r.map(|m| {
                let am = m.get(0).unwrap();
                (m[1].as_bytes()[0], am.start(), am.end())
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut results = Vec::new();
    for (i, group) in marks.windows(7).enumerate() {
        if !group.iter().map(|v| v.0).eq(b'A'..=b'G') {
            continue;
        }
        let mut options = Vec::new();
        let mut ranges = Vec::new();
        for (j, marker) in group.iter().enumerate() {
            let end = marks.get(i + j + 1).map_or(text.len(), |v| v.1);
            let chunk = &text[marker.2..end];
            let stop = SENTENCE_BREAK
                .find(chunk)
                .map_err(|e| e.to_string())?
                .map_or(chunk.len(), |m| m.start());
            let value = flat(&chunk[..stop]);
            if !(3..=50).contains(&words(&value).len()) || CHINESE.is_match(&value) {
                break;
            }
            ranges.push((marker.2, end));
            options.push(value);
        }
        if options.len() == 7 {
            results.push(Bank {
                start: group[0].1,
                ranges,
                options,
            });
        }
    }
    Ok(results)
}
pub fn choice_evidence(pages: &[&str]) -> Result<String, String> {
    let mut all = Vec::new();
    for p in pages {
        all.extend(banks(p)?)
    }
    let Some(first) = all.first() else {
        return Ok(String::new());
    };
    if first.options.iter().any(|v| !END.is_match(v)) {
        let lines = first
            .options
            .iter()
            .zip('A'..='G')
            .map(|(v, k)| format!(r"[ \t]*{k}[.．、][ \t]*{}[ \t]*", regex::escape(v)))
            .collect::<Vec<_>>()
            .join(r"\r?\n");
        let line = Regex::new(&format!(r"(?m)^{lines}$")).map_err(|e| e.to_string())?;
        if !pages.iter().any(|p| line.is_match(p)) {
            return Ok(String::new());
        }
    }
    if first
        .options
        .iter()
        .any(|v| !v.chars().next().is_some_and(char::is_uppercase) || BAD_NUMBER.is_match(v))
        || all.iter().skip(1).any(|b| {
            b.options
                .iter()
                .zip(&first.options)
                .any(|(a, b)| words(a) != words(b))
        })
    {
        return Ok(String::new());
    }
    Ok(first
        .options
        .iter()
        .zip('A'..='G')
        .map(|(v, k)| format!("{k}. {v}"))
        .collect::<Vec<_>>()
        .join("\n"))
}
/// Return the actual text preceding the option bank and the complete option wording.
pub fn paper_bank(text: &str) -> Result<Option<(String, BTreeMap<char, String>)>, String> {
    let tagged = LETTER_START.replace_all(text, "$1. ");
    if choice_evidence(&[&tagged])?.is_empty() {
        return Ok(None);
    }
    let all = LABEL
        .captures_iter(&tagged)
        .map(|x| x.map(|m| m[1].as_bytes()[0]))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if all
        .windows(7)
        .filter(|w| w.iter().copied().eq(b'A'..=b'G'))
        .count()
        != 1
    {
        return Ok(None);
    }
    let mut bs = banks(&tagged)?;
    let Some(bank) = bs.pop() else {
        return Ok(None);
    };
    let mut choices = BTreeMap::new();
    for (j, ((start, end), expected)) in bank.ranges.into_iter().zip(bank.options).enumerate() {
        let full = if j == 6 {
            flat(NEXT.split(&tagged[start..]).next().unwrap_or_default())
        } else {
            flat(&tagged[start..end])
        };
        if full != expected
            && (full.chars().count() > 450
                || if j < 6 {
                    BAD_OPTION.is_match(&full).map_err(|e| e.to_string())?
                } else {
                    CHINESE.is_match(&full) || !full.ends_with(['.', '!', '?'])
                })
        {
            return Ok(None);
        }
        choices.insert(char::from(b'A' + j as u8), full);
    }
    Ok(Some((tagged[..bank.start].to_string(), choices)))
}
fn five_blanks(passage: &str) -> Result<Option<BTreeSet<u32>>, String> {
    let passage = RULE.replace_all(passage, " ");
    let passage = DIGIT_LINE.replace_all(&passage, "$1 ");
    let ns = MARK
        .captures_iter(&passage)
        .map(|m| {
            m.map_err(|e| e.to_string())
                .and_then(|m| m[1].parse::<u32>().map_err(|e| e.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut runs = ns
        .windows(5)
        .filter(|v| v.iter().copied().eq(v[0]..v[0] + 5))
        .map(|v| v[0])
        .collect::<Vec<_>>();
    if runs.is_empty() {
        let mut positions = BTreeMap::<u32, Vec<usize>>::new();
        for (i, &n) in ns.iter().enumerate() {
            positions.entry(n).or_default().push(i);
        }
        for &n in positions.keys() {
            let Some(indexes) = (n..n + 5)
                .map(|k| positions.get(&k).filter(|v| v.len() == 1).map(|v| v[0]))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if indexes.is_sorted() {
                runs.push(n)
            }
        }
    }
    Ok(if runs.len() == 1 {
        Some((runs[0]..runs[0] + 5).collect())
    } else {
        None
    })
}
pub fn printed_boundary(
    page: &str,
    following: &str,
) -> Result<Option<(String, BTreeSet<u32>, bool)>, String> {
    let Some(header) = TITLE.find_iter(page).last() else {
        return Ok(None);
    };
    let first = &page[header.end()..];
    let mut texts = vec![(first.to_owned(), false)];
    if let (Some(a), Some(b)) = (FOOTER.captures(first), FOOTER.captures(following))
        && a[1]
            .parse::<i32>()
            .ok()
            .zip(b[1].parse::<i32>().ok())
            .is_some_and(|(a, b)| b == a + 1)
        && following
            .trim_start()
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
    {
        let body = &first[..a.get(0).unwrap().start()];
        if body
            .trim_end()
            .as_bytes()
            .last()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b',')
        {
            texts.push((format!("{body}\n{following}"), true));
        }
    }
    for (src, across) in texts {
        if !TITLE.is_match(&src)
            && let Some((prompt, _)) = paper_bank(&src)?
            && let Some(numbers) = five_blanks(&prompt)?
        {
            return Ok(Some((page[..header.start()].into(), numbers, across)));
        }
    }
    Ok(None)
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub kind: &'static str,
    pub numbers: BTreeSet<u32>,
    pub pages: BTreeSet<i64>,
}
pub fn sections(photos: &[Value]) -> Result<Vec<Section>, String> {
    let mut result = Vec::new();
    for (i, p) in photos.iter().enumerate() {
        let Some(page) = p["image_number"].as_i64() else {
            continue;
        };
        let next = photos.get(i + 1).filter(|v| {
            !p["question_id"].is_null()
                && p["question_id"] == v["question_id"]
                && page.checked_add(1) == v["image_number"].as_i64()
        });
        let Some((before, blanks, across)) =
            printed_boundary(s(&p["text"]), next.map_or("", |v| s(&v["text"])))?
        else {
            continue;
        };
        let stems = crate::service::question_review::printed(&before);
        let Some(first) = blanks.first() else {
            continue;
        };
        let reading = (1..*first)
            .rev()
            .take_while(|n| {
                stems
                    .get(&i64::from(*n))
                    .is_some_and(|fields| fields.iter().any(|v| v.0 == "阅读理解"))
            })
            .collect::<BTreeSet<_>>();
        if reading.len() < 2
            || reading
                .iter()
                .all(|n| matches!(paper_section(*n), None | Some("阅读理解")))
                && blanks
                    .iter()
                    .all(|n| matches!(paper_section(*n), None | Some("七选五")))
        {
            continue;
        }
        result.push(Section {
            kind: "阅读理解",
            numbers: reading,
            pages: [page].into(),
        });
        result.push(Section {
            kind: "七选五",
            numbers: blanks,
            pages: if across {
                [page, page + 1].into()
            } else {
                [page].into()
            },
        });
    }
    Ok(result)
}
fn images(t: &Value) -> BTreeSet<i64> {
    items(&t["images"])
        .iter()
        .filter_map(Value::as_i64)
        .collect()
}
fn explicit(text: &str) -> BTreeSet<u32> {
    static NUM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A\s*第?\s*(\d{1,3})(?:\s*[-~～—–至]\s*(\d{1,3}))?\s*[空题]?\s*\z").unwrap()
    });
    let mut out = BTreeSet::new();
    for chunk in text.split([',', '，', '、', '；', ';']) {
        let Some(m) = NUM.captures(chunk) else {
            return BTreeSet::new();
        };
        let Some(a) = m[1].parse::<u32>().ok() else {
            return BTreeSet::new();
        };
        let b = m.get(2).and_then(|v| v.as_str().parse().ok()).unwrap_or(a);
        if a == 0 || b < a || b >= a + 100 {
            return BTreeSet::new();
        }
        out.extend(a..=b);
    }
    out
}
pub fn place(tasks: &[Value], named: &BTreeSet<u32>, sections: &[Section]) -> Vec<Value> {
    let original = tasks
        .iter()
        .map(|t| explicit(s(&t["targets"])))
        .collect::<Vec<_>>();
    let mut placed = original.clone();
    for sec in sections {
        let homes: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t["type"] == sec.kind && !images(t).is_disjoint(&sec.pages))
            .map(|(i, _)| i)
            .collect();
        let established = homes
            .iter()
            .copied()
            .filter(|i| !original[*i].is_disjoint(&sec.numbers))
            .collect::<Vec<_>>();
        let choices = if established.is_empty() {
            &homes
        } else {
            &established
        };
        let &[h] = choices.as_slice() else { continue };
        if original[h].is_empty()
            && !matches!(
                s(&tasks[h]["targets"]),
                "全部" | "全部可见题" | "整篇" | "全篇"
            )
        {
            continue;
        }
        for n in &sec.numbers {
            if sections
                .iter()
                .any(|o| (o.kind != sec.kind || o.pages != sec.pages) && o.numbers.contains(n))
            {
                continue;
            }
            let sources = tasks
                .iter()
                .enumerate()
                .filter(|(i, t)| {
                    super::is_objective(s(&t["type"]))
                        && t["type"] != sec.kind
                        && !crate::config::truthy(&t["material"])
                        && !crate::config::truthy(&t["focus"])
                        && original[*i].contains(n)
                        && !images(t).is_disjoint(&sec.pages)
                })
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            if !sources.is_empty() || named.contains(n) && !original.iter().any(|ns| ns.contains(n))
            {
                for i in sources {
                    placed[i].remove(n);
                }
                if !original[h].is_empty() {
                    placed[h].insert(*n);
                }
            }
        }
    }
    let mut result = Vec::new();
    for ((t, ns), old) in tasks.iter().zip(placed).zip(original) {
        if ns == old {
            result.push(t.clone());
            continue;
        }
        if ns.is_empty() {
            continue;
        }
        let mut t = t.clone();
        t["targets"] = super::targets(&ns).into();
        if t["type"] == "七选五"
            && !crate::config::truthy(&t["material"])
            && !crate::config::truthy(&t["focus"])
        {
            let banks = sections
                .iter()
                .filter(|o| {
                    o.kind == "七选五" && ns.is_subset(&o.numbers) && o.pages.is_subset(&images(&t))
                })
                .collect::<Vec<_>>();
            if let [bank] = banks.as_slice() {
                t["images"] = serde_json::json!(bank.pages)
            }
        }
        result.push(t)
    }
    result
}

/// Option letters that begin a line ("√ G. People come…"), optionally within the first lines only.
fn option_letters(text: &str, first_lines: Option<usize>) -> BTreeSet<char> {
    static LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*[√✓]?\s*([A-G])\s*[.．、]\s*\S").unwrap());
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .take(first_lines.unwrap_or(usize::MAX))
        .filter_map(|l| LINE.captures(l))
        .filter_map(|c| c[1].chars().next())
        .collect()
}
/// A seven-from-five option bank whose last option starts the next photo of the same ticket
/// ("G选项在下一张图的最上方"). When the task's photos show at least four option letters but
/// lack one or two, and exactly one later photo of this ticket begins with exactly those
/// letters, that photo joins the task (AA-050, ticket 469).
pub fn complete_option_banks(tasks: &mut [Value], catalog: &[Value], ticket: &Value) {
    for t in tasks.iter_mut().filter(|t| t["type"] == "七选五") {
        let own = images(t);
        let Some(&last) = own.iter().max() else {
            continue;
        };
        let have: BTreeSet<char> = catalog
            .iter()
            .filter(|p| p["image_number"].as_i64().is_some_and(|n| own.contains(&n)))
            .flat_map(|p| option_letters(s(&p["text"]), None))
            .collect();
        let missing: BTreeSet<char> = ('A'..='G').filter(|c| !have.contains(c)).collect();
        // Only the last options can run onto the next photo.
        if have.len() < 4
            || missing.is_empty()
            || missing.len() > 2
            || missing.first() <= have.last()
        {
            continue;
        }
        let found = catalog
            .iter()
            .filter(|p| !ticket.is_null() && p["question_id"] == *ticket)
            .filter_map(|p| Some((p["image_number"].as_i64()?, p)))
            .filter(|(n, p)| {
                *n > last && missing.is_subset(&option_letters(s(&p["text"]), Some(3)))
            })
            .map(|(n, _)| n)
            .collect::<BTreeSet<_>>();
        if let [n] = found.iter().collect::<Vec<_>>().as_slice()
            && let Some(list) = t["images"].as_array_mut()
        {
            list.push((**n).into());
        }
    }
}

#[cfg(test)]
mod option_bank_tests {
    use super::*;
    use serde_json::json;

    fn photo(n: i64, ticket: i64, text: &str) -> Value {
        json!({"image_number": n, "question_id": ticket, "text": text})
    }
    fn bank(extra: &[Value]) -> Vec<Value> {
        let mut catalog = vec![
            photo(
                17,
                469,
                "√A. But something felt off.\nB. Ren's story is not unique.\nC. They remove barriers between friends.",
            ),
            photo(
                18,
                469,
                "D. They lower the pressure of socializing.\nE. Connection is more available than we think.\nF. What began in apartments quickly outgrew them.\n使用时间： G. People come",
            ),
            photo(19, 469, "2026年12月5日上午\n使用时间： G. People come"),
        ];
        catalog.extend_from_slice(extra);
        catalog
    }
    fn tasks() -> Vec<Value> {
        vec![
            json!({"type":"七选五","targets":"37,39","images":[17,18]}),
            json!({"type":"完形填空","targets":"47","images":[20]}),
        ]
    }

    #[test]
    fn fs_ticket_028_option_on_the_next_photo_joins_the_seven_from_five_task() {
        // AA-050, ticket 469: G sits at the top of the cloze photo.
        let next = photo(
            20,
            469,
            "2月5日上午 组编人\nälit\n√ G. People come to these gatherings mainly to escape loneliness\n第三部分 语言运用",
        );
        let mut found = tasks();
        complete_option_banks(&mut found, &bank(std::slice::from_ref(&next)), &json!(469));
        assert_eq!(found[0]["images"], json!([17, 18, 20]));
        assert_eq!(found[1]["images"], json!([20]));
        // Two later photos that could hold G: nothing is guessed.
        let mut twice = tasks();
        let again = photo(
            21,
            469,
            "G. People come to these gatherings mainly to escape loneliness",
        );
        complete_option_banks(&mut twice, &bank(&[next.clone(), again]), &json!(469));
        assert_eq!(twice[0]["images"], json!([17, 18]));
        // A photo from another ticket is never pulled in.
        let mut other = tasks();
        let old = photo(
            20,
            461,
            "G. People come to these gatherings mainly to escape loneliness",
        );
        complete_option_banks(&mut other, &bank(&[old]), &json!(469));
        assert_eq!(other[0]["images"], json!([17, 18]));
        // Leading letters missing from the task come from an earlier page, never from a
        // later reading page that happens to start with "A. … B. …".
        let mut leading = tasks();
        let tail = vec![
            photo(17, 469, "C. c\nD. d\nE. e\nF. f\nG. g"),
            photo(
                20,
                469,
                "A. Greater safety.\nB. Lower cost.\nC. Wider coverage.",
            ),
        ];
        complete_option_banks(&mut leading, &tail, &json!(469));
        assert_eq!(leading[0]["images"], json!([17, 18]));
        // A bank that already shows every option is left alone.
        let mut whole = tasks();
        let full = vec![
            photo(17, 469, "A. a\nB. b\nC. c\nD. d\nE. e\nF. f\nG. g"),
            next,
        ];
        complete_option_banks(&mut whole, &full, &json!(469));
        assert_eq!(whole[0]["images"], json!([17, 18]));
    }
}
