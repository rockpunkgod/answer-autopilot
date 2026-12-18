//! Questions the local text review cannot place in their passage are solved
//! once more from the original pages (AA-183). An equal reading supports the
//! answer. A different one only raises the question: in a trial on 214 printed
//! questions it differed four times and was right once, so the judge must agree
//! in every vote before the answer changes (see `verdict::check`).
use super::*;

/// The same option, or wordings of one blank that accept each other.
pub fn agrees(a: &str, b: &str, blanks: bool) -> bool {
    if blanks { keys::answer_fits(a, b, true) || keys::answer_fits(b, a, true) } else { a == b }
}

fn letters(text: &str) -> String {
    // "E. Strong leaders" and "Strong leaders" are the same option.
    let text = text.trim_start();
    let labelled = matches!(text.as_bytes(), [b'A'..=b'G', b'.' | b' ', ..]) || text.chars().nth(1).is_some_and(|c| "．、:：".contains(c));
    let text = if labelled { text.get(1..).unwrap_or("") } else { text };
    text.chars().filter(char::is_ascii_alphabetic).flat_map(char::to_lowercase).take(80).collect()
}

/// The whole option written after "18 F" in our summary. The summary parser keeps
/// only its first words, too few to tell two options with one opening apart.
fn option_words(summary: &str, number: &str) -> String {
    let Ok(head) = regex::Regex::new(&format!(r"(?:^|[^\d])0*{number}\s*[.、:：]?\s*[A-G][.．]?\s+")) else {
        return String::new();
    };
    let Some(found) = head.find(summary) else { return String::new() };
    let rest = &summary[found.end()..];
    let end = ["；", ";", "\n", "，", "。", " / "].iter().filter_map(|stop| rest.find(stop)).min().unwrap_or(rest.len());
    rest[..end].to_owned()
}

/// Disputes the photo is read for once more. A grammar blank, and a choice whose
/// words equal ours under another letter, are then settled without a judge: our
/// letters come from recognised text, where a handwritten mark can hide or shift
/// the printed label (AA-194, ticket 666). Any other blank only reaches the judge
/// when the second reading repeats it, because a number hidden under handwriting
/// makes a reader answer the wrong blank (ticket 698).
pub fn recheck(summary: &str, report: &mut Report, kind: &str) -> BTreeSet<u32> {
    let mut again = BTreeSet::new();
    for (n, row) in report.disputes.as_object_mut().into_iter().flatten() {
        if !truthy(&row["picture"]) {
            continue;
        }
        let (mine, seen) = (letters(&option_words(summary, n)), letters(s(row, "option")));
        let mine = mine.as_str();
        // The whole option, not a shared opening such as "To show the importance of".
        let (short, long) = if mine.len() <= seen.len() { (mine, seen.as_str()) } else { (seen.as_str(), mine) };
        let relabelled = short.len() >= 12 && long.starts_with(short) && short.len() * 5 >= long.len() * 4;
        if relabelled {
            row["reason"] = format!("原图上“{}”这一句印的是 {} 项，按原图的字母讲。", s(row, "option"), s(row, "letter")).into();
            row["relabelled"] = true.into();
        }
        if (relabelled || matches!(kind, "语法填空" | "七选五" | "完形填空")) && let Ok(number) = n.parse() {
            again.insert(number);
        }
    }
    again
}

/// Rechecked disputes still waiting for a repeat. After one failed repeat, only
/// those the photo settles without a judge (a grammar blank, the same option
/// under another letter) get a third reading.
pub fn unsettled(report: &Report, again: &BTreeSet<u32>, blanks: bool) -> BTreeSet<u32> {
    again
        .iter()
        .copied()
        .filter(|n| {
            let row = &report.disputes[n.to_string()];
            !truthy(&row["twice"])
                && !truthy(&row["refuted"])
                && (!truthy(&row["read_again"]) || blanks || truthy(&row["relabelled"]))
        })
        .collect()
}

/// Mark the disputes a further reading repeats, and those it takes back by
/// agreeing with our answer.
pub fn confirm(report: &mut Report, second: &Value, chosen: &Value, blanks: bool) {
    for (n, row) in report.disputes.as_object_mut().into_iter().flatten() {
        if second.get(n).is_some_and(|v| agrees(s(v, "letter"), s(chosen, n), blanks)) {
            row["refuted"] = true.into();
        } else if second.get(n).is_some_and(|v| agrees(s(v, "letter"), s(row, "letter"), blanks)) {
            row["twice"] = true.into();
            if blanks || truthy(&row["relabelled"]) {
                row["direct"] = true.into();
            }
        }
        row["read_again"] = true.into();
    }
}

pub fn review(
    kind: &str,
    chosen: &Value,
    report: &mut Report,
    mut read: impl FnMut(&BTreeSet<u32>) -> Result<Value>,
) -> Result<()> {
    let wanted: BTreeSet<u32> = report
        .unchecked
        .iter()
        .filter(|n| chosen.get(n.as_str()).is_some())
        .filter_map(|n| n.parse().ok())
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let found = read(&wanted)?;
    for n in wanted.iter().map(u32::to_string) {
        let Some(mut v) = found.get(&n).cloned() else { continue };
        v["picture"] = true.into();
        if agrees(s(&v, "letter"), s(chosen, &n), kind == "语法填空") {
            report.checked[&n] = v;
        } else {
            v["confirmed"] = true.into();
            report.disputes[&n] = v;
        }
    }
    let Report {
        checked,
        disputes,
        unchecked,
    } = report;
    unchecked.retain(|n| checked.get(n).is_none() && disputes.get(n).is_none());
    // Each question was read alone, so one option chosen twice shows only here.
    if kind == "七选五" {
        collisions(chosen, checked, disputes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unread(numbers: &[&str]) -> Report {
        Report {
            checked: json!({}),
            disputes: json!({}),
            unchecked: numbers.iter().map(|n| n.to_string()).collect(),
        }
    }
    fn row(letter: &str) -> Value {
        json!({"letter":letter,"quote":"a synthetic printed sentence","reason":"依据在末句"})
    }

    #[test]
    fn fs_verify_036_an_independent_reading_supports_or_questions_the_answer() {
        let chosen = json!({"21":"A","22":"B","25":"A"});
        let mut report = unread(&["21", "22", "25"]);
        review("阅读理解", &chosen, &mut report, |numbers| {
            assert_eq!(numbers.iter().copied().collect::<Vec<_>>(), [21, 22, 25]);
            // The page of question 25 is missing, so it is not answered.
            Ok(json!({"21":row("A"),"22":row("C")}))
        })
        .unwrap();
        assert_eq!(number_keys(&report.checked), ["21"]);
        assert_eq!(number_keys(&report.disputes), ["22"]);
        assert_eq!(report.disputes["22"]["picture"], true);
        assert_eq!(report.unchecked, ["25"]);

        let source = json!({});
        let (notes, warnings) = assessment("21 A，22 B，25 A", &report, &source, false);
        assert_eq!(notes[0], "看原图独立复核相符：第21题");
        // A question nobody re-read is noted, not reported as a disagreement.
        assert!(notes[1].contains("第25题原文语义未核对"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("第22题讲解 B；看原图独立作答选 C"));
    }

    // AA-194, ticket 666: the right sentences, each under its neighbour's letter.
    #[test]
    fn fs_verify_043_the_same_sentence_under_another_letter_is_read_again() {
        let mut report = unread(&[]);
        let seen = |letter: &str, option: &str| {
            let mut v = row(letter);
            v["picture"] = true.into();
            v["option"] = option.into();
            v
        };
        report.disputes = json!({
            "18": seen("E", "E. Strong leaders share their knowledge and celebrate"),
            "22": seen("C", "To show the importance of exercise"),
            "19": seen("A", "Leadership requires time"),
            "20": seen("F", "Not to mention, you'll most likely"),
            "21": row("B"),
        });
        let summary = "18 F Strong leaders share their knowledge and celebrate.；19 G Being part of an organized school group；20 E Not to mention, you'll most likely work；21 C Some other words here；22 A To show the importance of sleep";
        assert_eq!(recheck(summary, &mut report, "阅读理解"), [18, 20].into());
        assert_eq!(recheck(summary, &mut report, "七选五"), [18, 19, 20, 22].into());
        assert!(s(&report.disputes["18"], "reason").contains("印的是 E 项"));
        let chosen = json!({"18":"F","19":"G","20":"E","22":"A"});
        confirm(&mut report, &json!({"18":{"letter":"E"},"19":{"letter":"A"},"20":{"letter":"B"},"22":{"letter":"A"}}), &chosen, false);
        assert_eq!(report.disputes["22"]["refuted"], true, "a reading that returns to our answer ends it");
        assert_eq!(report.disputes["18"]["direct"], true);
        assert!(report.disputes["20"]["twice"].is_null());
        // After one failed repeat only the relabelled option is read a third time.
        assert_eq!(unsettled(&report, &[18, 19, 20].into(), false), [20].into());
        confirm(&mut report, &json!({"20":{"letter":"F"}}), &chosen, false);
        assert_eq!(report.disputes["20"]["direct"], true);
        // Repeated, a different sentence still needs the judge.
        assert_eq!((&report.disputes["19"]["twice"], &report.disputes["19"]["direct"]), (&json!(true), &Value::Null));
        // Every grammar blank the photo reads differently is read once more.
        let mut blanks = unread(&[]);
        blanks.disputes = json!({"1": seen("and", "")});
        assert_eq!(recheck("1 study", &mut blanks, "语法填空"), [1].into());
        confirm(&mut blanks, &json!({"1":{"letter":"and"}}), &json!({"1":"study"}), true);
        assert_eq!(blanks.disputes["1"]["direct"], true);
    }

    #[test]
    fn fs_verify_036_a_failed_reading_leaves_questions_unchecked() {
        let chosen = json!({"21":"A"});
        let mut report = unread(&["21"]);
        assert!(review("阅读理解", &chosen, &mut report, |_| Err("HTTP_500".into())).is_err());
        assert_eq!(report.unchecked, ["21"]);
        // Nothing left to place: no request at all.
        review("阅读理解", &chosen, &mut unread(&[]), |_| panic!("no reading needed")).unwrap();
    }

    #[test]
    fn fs_verify_036_one_option_for_two_gaps_is_not_confirmed_by_separate_readings() {
        let chosen = json!({"36":"D","38":"D"});
        let mut report = unread(&["38"]);
        report.checked["36"] = row("D");
        review("七选五", &chosen, &mut report, |_| Ok(json!({"38":row("D")}))).unwrap();
        let warnings = assessment("36 D，38 D", &report, &json!({}), false).1;
        assert!(warnings.iter().any(|w| w.contains("同时选给第36、38空")), "{warnings:?}");
    }
}
