//! Questions the local text review cannot place in their passage are solved
//! once more from the original pages (AA-183). An equal reading supports the
//! answer. A different one only raises the question: in a trial on 214 printed
//! questions it differed four times and was right once, so the judge must agree
//! in every vote before the answer changes (see `verdict::check`).
use super::*;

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
        if v["letter"] == chosen[&n] {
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
        let (notes, warnings) = assessment("21 A，22 B，25 A", &report, &source);
        assert_eq!(notes[0], "看原图独立复核相符：第21题");
        // A question nobody re-read is noted, not reported as a disagreement.
        assert!(notes[1].contains("第25题原文语义未核对"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("第22题讲解 B；看原图独立作答选 C"));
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
        let warnings = assessment("36 D，38 D", &report, &json!({})).1;
        assert!(warnings.iter().any(|w| w.contains("同时选给第36、38空")), "{warnings:?}");
    }
}
