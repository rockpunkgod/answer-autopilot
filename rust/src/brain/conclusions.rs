//! The teacher closes each question with a machine mark such as 〔12=D〕. It is
//! taken out before anything else reads the reply, so no student ever sees it,
//! and the answer check compares it with the closing summary instead of guessing
//! the conclusion from free wording ("A的Encouraged最贴") (AA-184).
use super::*;

pub const GUIDANCE: &str = "每讲完一题，在这题最后一句后面紧跟一个内部标记，写法是〔题号=答案〕，选择题写字母，填空题写所填的词，例如〔12=D〕、〔56=had been built〕。标记由程序删除，学生看不到，所以正文照常把结论说清楚，不要提到标记。没有定下答案的题不写标记。标记不能代替结尾的【汇总】：全部讲完后，仍按要求另起一段写【汇总】。";

// 〔12=D〕, 〔12、13=D、A〕 and 〔12-13=DA〕. Wording such as 〔第56空〕 has no "=" and
// is ordinary text.
static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^〔\s*(?:第)?(\d{1,3}(?:\s*[-—–~～、,，/到至和]\s*\d{1,3})*)\s*(?:题|空)?\s*[=＝:：]").unwrap()
});
// The model may reach for another bracket. Only a lone option letter is a mark
// there; "(1=not at all, 10=extremely)" is part of the explanation.
static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[［\[【（(]\s*(?:第)?(\d{1,3})(?:题|空)?\s*[=＝]\s*([A-G])\s*[］\]】）)]").unwrap()
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{1,3}").unwrap());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conclusion {
    pub number: String,
    pub answer: String,
    /// The explanation between the previous mark and this one.
    pub section: String,
}

fn key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Conclusion {
    /// Later steps may rewrite the draft. A mark only speaks for text that is
    /// still there, recognised by the words right before it.
    pub fn still_in(&self, body: &str) -> bool {
        let section = key(&self.section);
        let n = section.chars().count();
        let end: String = section.chars().skip(n.saturating_sub(12)).collect();
        n >= 6 && key(body).contains(&end)
    }
}

/// The byte length of an opened mark and the answer written in it. A mark that
/// is never closed ends with its sentence, so no half of it stays in the text.
fn closed(rest: &str) -> (usize, &str) {
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    if let Some(end) = line.find('〕') {
        return (end + '〕'.len_utf8(), line[..end].trim());
    }
    let sentence = line.find(['。', '！', '？', '；']).unwrap_or(line.len());
    let end = line[..sentence]
        .find([')', '）', ']', '］', '】'])
        .filter(|&i| !line[..i].contains(['(', '（', '[', '［', '【']));
    match end {
        Some(i) => (
            i + line[i..].chars().next().map_or(0, char::len_utf8),
            line[..i].trim(),
        ),
        None => (sentence, line[..sentence].trim()),
    }
}

fn answers(numbers: &str, answer: &str) -> Vec<(String, String)> {
    let numbers: Vec<_> = NUMBER
        .find_iter(numbers)
        .map(|m| m.as_str().trim_start_matches('0').to_owned())
        .collect();
    if let [only] = numbers.as_slice() {
        return vec![(only.clone(), answer.to_owned())];
    }
    let mut parts: Vec<_> = answer
        .split(['、', '，', ',', '/', ' '])
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .collect();
    if parts.len() == 1 && parts[0].bytes().all(|b| (b'A'..=b'G').contains(&b)) {
        parts = parts[0].chars().map(String::from).collect();
    }
    if parts.len() == numbers.len() {
        numbers.into_iter().zip(parts).collect()
    } else {
        // Still removed from the text; the wording rules judge these questions.
        vec![]
    }
}

pub fn take(reply: &str) -> (String, Vec<Conclusion>) {
    let mut marks = Vec::new();
    let mut text = String::with_capacity(reply.len());
    let mut section = 0;
    let mut at = 0;
    while let Some(next) = reply[at..].find(['〔', '［', '[', '【', '（', '(']) {
        let start = at + next;
        let rest = &reply[start..];
        let (length, found) = if let Some(m) = HEAD.captures(rest) {
            let head = m.get(0).unwrap().end();
            let (end, answer) = closed(&rest[head..]);
            (head + end, answers(&m[1], answer))
        } else if let Some(m) = PLAIN.captures(rest) {
            let number = m[1].trim_start_matches('0').to_owned();
            (m.get(0).unwrap().end(), vec![(number, m[2].to_owned())])
        } else {
            let skip = rest.chars().next().map_or(1, char::len_utf8);
            text.push_str(&reply[at..start + skip]);
            at = start + skip;
            continue;
        };
        text.push_str(reply[at..start].trim_end_matches([' ', '\t']));
        for (number, answer) in found {
            marks.push(Conclusion {
                number,
                answer,
                section: reply[section..start].trim().to_owned(),
            });
        }
        at = start + length;
        section = at;
    }
    if at == 0 {
        return (reply.to_owned(), marks);
    }
    text.push_str(&reply[at..]);
    (SPACING.replace_all(&text, "\n\n").trim().to_owned(), marks)
}

/// The marks stand in for a closing summary the teacher left out. Without one
/// the option, answer key and wording checks are all skipped (AA-190).
pub fn closing(text: String, marks: &[Conclusion]) -> String {
    let clean = crate::segments::split_unclear(&text).0;
    // A short last line such as 第56空填 had been built also passes for a summary.
    let found = crate::segments::split_summary(&clean).1;
    let numbers: Vec<_> = NUMBER.find_iter(found).map(|n| n.as_str().trim_start_matches('0')).collect();
    if clean.contains("【汇总】") || marks.iter().all(|m| numbers.contains(&m.number.as_str())) {
        return text;
    }
    let mut listed: Vec<(&str, &str)> = Vec::new();
    for mark in marks.iter().filter(|m| !m.answer.trim().is_empty()) {
        match listed.iter_mut().find(|(n, _)| *n == mark.number) {
            Some(last) => last.1 = mark.answer.trim(),
            None => listed.push((&mark.number, mark.answer.trim())),
        }
    }
    let listed = listed.iter().map(|(n, a)| format!("{n} {a}")).collect::<Vec<_>>();
    if listed.is_empty() { text } else { format!("{text}\n\n【汇总】{}", listed.join("，")) }
}

/// Ask for marks where a question has one definite answer.
pub fn wanted(kind: &str) -> bool {
    matches!(kind, "阅读理解" | "七选五" | "完形填空" | "语法填空")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_verify_035_conclusion_marks_never_reach_the_student() {
        let reply = "第12题看第二段，A的Encouraged最贴。〔12=A〕\n\n第13题先排除 B，再看末句。\n〔第13题＝D〕\n\n接着第56空填 had been built 〔56=had been built〕。\n\n【汇总】12 A encouraged，13 D late，56 had been built";
        let (text, marks) = take(reply);
        assert_eq!(
            text,
            "第12题看第二段，A的Encouraged最贴。\n\n第13题先排除 B，再看末句。\n\n接着第56空填 had been built。\n\n【汇总】12 A encouraged，13 D late，56 had been built"
        );
        let found: Vec<_> = marks.iter().map(|m| (m.number.as_str(), m.answer.as_str())).collect();
        assert_eq!(found, [("12", "A"), ("13", "D"), ("56", "had been built")]);
        assert!(marks[1].section.starts_with("第13题先排除"));
        for other in ["结论在末句。（12=A）", "结论在末句。(第12题=A)", "结论在末句。【12＝A】"] {
            let (text, marks) = take(other);
            assert_eq!((text.as_str(), marks.len()), ("结论在末句。", 1));
        }
        // A mark written in another shape must leave nothing behind either.
        for (reply, text, answers) in [
            ("填 should be done。〔56=(should) be done〕接着看。", "填 should be done。接着看。", vec!["(should) be done"]),
            ("填 that。〔56=that（可省略）〕", "填 that。", vec!["that（可省略）"]),
            ("先 D 后 A。〔12-13=DA〕", "先 D 后 A。", vec!["D", "A"]),
            ("先 D 后 A。〔12、13=D、A〕", "先 D 后 A。", vec!["D", "A"]),
            ("先 D 后 A。〔12-14=D〕", "先 D 后 A。", vec![]),
            ("选 D。〔12：D〕", "选 D。", vec!["D"]),
            ("选 D。〔12题：D〕", "选 D。", vec!["D"]),
            ("填 which。〔56=which/that", "填 which。", vec!["which/that"]),
            ("选 A。〔12=A）然后看第13题。", "选 A。然后看第13题。", vec!["A"]),
            ("选 A。〔12=A\n\n第13题看末句。", "选 A。\n\n第13题看末句。", vec!["A"]),
        ] {
            let (left, marks) = take(reply);
            assert_eq!(left, text, "{reply}");
            assert_eq!(marks.iter().map(|m| m.answer.as_str()).collect::<Vec<_>>(), answers, "{reply}");
        }
        // Ordinary brackets and equations are left alone.
        for plain in [
            "选 B（见第3段）。",
            "原句 [in the 1990s] 是时间状语。",
            "量表打分 (1=not at all, 10=extremely)，所以选 B。",
            "句子成分（1=主语，2=谓语）。",
            "回到〔第56空〕前后看。",
        ] {
            assert_eq!(take(plain), (plain.to_owned(), vec![]));
        }
    }

    // AA-190: with marks asked for, about one draft in ten closed without 【汇总】,
    // and an empty summary silently skips every later check.
    #[test]
    fn fs_verify_037_marks_restore_a_missing_summary() {
        let close = |reply: &str| {
            let (text, marks) = take(reply);
            closing(text, &marks)
        };
        assert_eq!(
            close("第12题看第二段，选 A。〔12=A〕\n\n第56空填 had been built。〔56=had been built〕"),
            "第12题看第二段，选 A。\n\n第56空填 had been built。\n\n【汇总】12 A，56 had been built"
        );
        // The last conclusion on a question is the one that stands.
        let twice = close("先看 B。〔12=B〕回到原文，应选 C。〔12=C〕");
        assert_eq!(crate::segments::split_summary(&twice).1, "12 C");
        // A summary the teacher wrote is kept as it is, as is a reply without marks.
        for kept in [
            "选 A。\n\n【汇总】12 A encouraged",
            "先找主句谓语，再看连词。",
            "第12题选 A。〔12=A〕\n12 A encouraged",
            "例句讲完了。\n\n【汇总】无",
        ]
        .map(|r| take(r).0)
        {
            let kept = kept.as_str();
            assert_eq!(close(kept), kept);
        }
        assert_eq!(close("选 A。〔12=A〕\n\n【汇总】12 A encouraged"), "选 A。\n\n【汇总】12 A encouraged");
        let unclear = close("第3空填 that。〔3=that〕\n【看不清】5");
        assert_eq!(crate::segments::split_unclear(&unclear).1, ["5"]);
        assert_eq!(crate::segments::split_summary(&unclear).1, "3 that");
        assert!(GUIDANCE.contains("标记不能代替结尾的【汇总】"));
    }

    #[test]
    fn fs_verify_035_a_rewritten_explanation_drops_its_old_mark() {
        let (text, marks) = take("第12题看第二段的转折，所以选 A。〔12=A〕");
        assert!(marks[0].still_in(&text));
        assert!(!marks[0].still_in("第12题回到第三段，末句说的是结果，选 C。"));
    }
}
