//! Read the letter a student wrote over a crossed-out answer. The grading pass
//! often takes the crossed-out letter, a tick or a neighbour's mark for the
//! correction: of nine corrections that contradicted our answer, seven were such
//! misreadings. Two readings of the page that agree were right 39 times out of 39
//! (AA-194), so only those may overrule an explanation or clear it.
use super::*;

const SYSTEM: &str = include_str!("../../resources/red_marks.txt");
const PENS: &str = include_str!("../../resources/pen_marks.txt");
const FRESH: &str = include_str!("../../resources/fresh_answer.txt");
/// Both readings found no rewritten letter beside the question.
pub const NONE: &str = "-";

pub fn messages(numbers: &BTreeSet<u32>, t: &Value, mut content: Value) -> Vec<Value> {
    let list = numbers.iter().map(u32::to_string).collect::<Vec<_>>().join("、");
    // A page may hold several exercises that each start again at 1.
    let material = front(s(&t["material"]).trim(), 120);
    if let Some(first) = content.get_mut(0) {
        first["text"] = format!("题型：{}。所在篇目：{material}。只读这一篇的这些题：{list}", s(&t["type"])).into();
    }
    vec![json!({"role":"system","content":SYSTEM}), json!({"role":"user","content":content})]
}

/// What to look at next: the pages of the task, or the lines around one question with the colour
/// of every stroke exaggerated.
pub enum Look {
    Pages,
    Lines(u32),
}

pub fn pen_messages(number: u32, lines: Value) -> Vec<Value> {
    let content = json!([{"type":"text","text":format!("题号：{number}")}, lines]);
    vec![json!({"role":"system","content":PENS}), json!({"role":"user","content":content})]
}

/// The printed question without the letters a student wrote into it. They are read along with the
/// print: behind a stem or an option (31 of 523 questions), in a blank ("____ BC They also help").
pub fn unwritten(item: &Value) -> Value {
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:([?？!！.。:：_＿"”)）])(?:\s+\d{1,2})?\s*[A-G]{1,3}|([A-Za-z])\s+[A-G]{2,3})\s*$"#).unwrap()
    });
    static FRONT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*[A-G]{1,3}\s+((?:What|Which|Why|How|Who|Where|When|According|The|In)\b)").unwrap());
    static BLANK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)(?:(_{2,})[ \t]*[A-G]{1,3}|(\b\d{2})[ \t]*[A-G])\.?([ \t]+[A-Z]|[ \t]*$)").unwrap());
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)([?？])[ \t]*[A-G]{1,3}[ \t]*$").unwrap());
    let end = |text: &str| END.replace(text, "$1$2").trim_end().to_owned();
    let mut item = item.clone();
    item["stem"] = FRONT.replace(&end(s(&item["stem"])), "$1").into_owned().into();
    for option in item["options"].as_object_mut().into_iter().flat_map(|o| o.values_mut()) {
        *option = end(s(option)).into();
    }
    item["passage"] = LINE.replace_all(&BLANK.replace_all(s(&item["passage"]), "$1$2$3"), "$1").into_owned().into();
    item
}

/// Question `number` from its print alone: no draft, no photo, nothing the student wrote.
pub fn fresh_messages(number: u32, print: &str) -> Vec<Value> {
    vec![
        json!({"role":"system","content":FRESH}),
        json!({"role":"user","content":format!("{print}\n\n只答第 {number} 题。")}),
    ]
}

/// The letters of another pen worth solving the question for. One the photo itself has settled (the
/// sentence meant stands under another option) is no opinion any more and goes. One option in two
/// blanks of a gap-fill cannot be right twice: the judge looks at both.
pub fn to_solve(pens: &mut Value, disputes: &Value, kind: &str, chosen: &Value) -> Value {
    pens.as_object_mut().unwrap().retain(|n, _| disputes[n.as_str()]["direct"] != true);
    let mut alone = pens.clone();
    alone.as_object_mut().unwrap().retain(|n, letter| {
        kind != "七选五" || !chosen.as_object().into_iter().flatten().any(|(m, l)| m != n && l == letter)
    });
    alone
}

/// Which letters of another pen stand. The paper cannot tell a correction copied from the key from
/// a change of mind: both leave the same marks. What can is an answer that owes nothing to the
/// student. Solved twice from the print alone, the question has to give that very letter both
/// times; a student's wrong letter and two wrong solutions would hardly be the same one. Asked
/// for an explanation by the course's method, the model gave the title question of ticket 903 as
/// A in half the runs, and as C in six fresh solutions out of six.
pub fn confirmed(pens: &Value, mut solve: impl FnMut(u32) -> Result<String, String>) -> Value {
    let mut firm = json!({});
    for (n, letter) in pens.as_object().into_iter().flatten() {
        let Ok(number) = n.parse::<u32>() else { continue };
        let mut same = || {
            solve(number)
                .ok()
                .and_then(|reply| serde_json::from_str::<Value>(reply.get(reply.find('{')?..=reply.rfind('}')?)?).ok())
                .is_some_and(|row| s(&row[n.as_str()]).trim() == s(letter))
        };
        if same() && same() {
            firm[n.as_str()] = letter.clone();
        }
    }
    firm
}

/// The letter that stands and the one it replaced, where that one was written in black or pencil
/// and this one in a coloured pen. An answer changed before marking is changed with the pen in
/// hand; another pen is mostly taken to correct it. Of the rewritten letters on twenty pages the
/// nine told apart like this, twice and in the same order, were all the right answer. One changed
/// with the same pen was not (AA-207).
fn other_pen(reply: &str) -> Option<(String, String)> {
    let row: Value = serde_json::from_str(reply.get(reply.find('{')?..=reply.rfind('}')?)?).ok()?;
    let letter = |key: &str| {
        let letter = s(&row[key]).trim();
        matches!(letter.as_bytes(), [b'A'..=b'G']).then(|| letter.to_owned())
    };
    let colour = |key: &str| s(&row[key]).trim().trim_end_matches('色');
    let (first, last) = (letter("first")?, letter("final")?);
    (first != last
        && matches!(colour("first_colour"), "黑" | "灰")
        && matches!(colour("final_colour"), "蓝" | "紫" | "红" | "绿"))
    .then_some((last, first))
}

/// (the letter that stands, the letter it replaced, written in red)
type Seen = (String, String, bool);

fn parse(reply: &str, numbers: &BTreeSet<u32>) -> BTreeMap<u32, Seen> {
    let rows = reply
        .find('{')
        .zip(reply.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(reply.get(a..=b)?).ok())
        .unwrap_or_default();
    numbers
        .iter()
        .filter_map(|n| {
            let row = rows.get(n.to_string())?;
            let letter = s(&row["final"]).trim();
            let standing = match letter.as_bytes() {
                [] if row["final"].is_string() || row["final"].is_null() => NONE,
                [b'A'..=b'G'] => letter,
                _ => return None,
            };
            Some((*n, (standing.to_owned(), s(&row["first"]).trim().to_owned(), s(&row["colour"]).contains('红'))))
        })
        .collect()
}

/// For each question: the letter both readings give, [`NONE`], or "" when they differ.
/// On a page the grading pass never saw (`unread`), only a red letter over the same
/// crossed-out one counts; a student may also have changed an answer before marking. So it is for
/// the questions there another reading `disputed`, unless the letter is the one of `ours`.
///
/// The second value holds the letters that go against `ours` and were written with another pen. A
/// student who did the page in pencil and then in ink has such letters too, right or wrong, and
/// where our answer differs theirs is the wrong one often enough: they are an opinion, unless
/// [`confirmed`].
pub fn agreed(
    numbers: &BTreeSet<u32>,
    unread: &BTreeSet<u32>,
    disputed: &BTreeSet<u32>,
    ours: &Value,
    mut look: impl FnMut(Look) -> Result<String, String>,
) -> Result<(Value, Value), String> {
    let a = parse(&look(Look::Pages)?, numbers);
    let against = |n: &u32, letter: &str| letter != NONE && s(&ours[n.to_string()]) != letter;
    let mut pens = json!({});
    for n in unread.union(disputed) {
        let Some((last, first, red)) = a.get(n) else { continue };
        if *red || !against(n, last) || first == last || !matches!(first.as_bytes(), [b'A'..=b'G']) {
            continue;
        }
        // A page that cannot be cut, or a reading that fails, proves nothing.
        let mut same = || {
            look(Look::Lines(*n)).ok().and_then(|reply| other_pen(&reply)).is_some_and(|(l, f)| l == *last && f == *first)
        };
        if same() && same() {
            pens[n.to_string()] = last.as_str().into();
        }
    }
    // A second reading can only confirm. With no correction to check and no red
    // rewriting found by the first, it would change nothing.
    let candidate = |n: &u32| a.get(n).is_some_and(|x| x.2 && x.0 != NONE && !x.1.is_empty() && x.1 != x.0);
    if numbers.iter().all(|n| unread.contains(n) && !candidate(n)) {
        return Ok((json!({}), pens));
    }
    let b = parse(&look(Look::Pages)?, numbers);
    let mut out = json!({});
    for n in numbers {
        let same = a.get(n).zip(b.get(n)).filter(|(x, y)| x.0 == y.0);
        let letter = same.map_or("", |(x, _)| x.0.as_str());
        let red = same.is_some_and(|(x, y)| x == y && x.2 && x.0 != NONE && !x.1.is_empty() && x.1 != x.0);
        let strict = unread.contains(n) || disputed.contains(n) && !letter.is_empty() && against(n, letter);
        if red || !strict {
            out[n.to_string()] = letter.into();
        }
    }
    Ok((out, pens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_verify_042_a_red_letter_counts_only_when_two_readings_agree() {
        let numbers: BTreeSet<u32> = [2, 3, 21, 31].into();
        let mut replies = vec![
            r#"{"2":{"first":"A","final":"C","sure":true},"3":{"first":"B","final":""},"21":{"first":"C","final":"A"},"31":{"final":"勾"}}"#,
            r#"好的 {"2":{"first":"A","final":"C","sure":false},"3":{"first":"B","final":null},"21":{"first":"C","final":""}}"#,
        ]
        .into_iter();
        let none = BTreeSet::new();
        let seen = agreed(&numbers, &none, &none, &json!({}), |_| Ok(replies.next().unwrap().to_owned())).unwrap().0;
        assert_eq!(seen, json!({"2":"C","3":NONE,"21":"","31":""}));
        assert!(agreed(&numbers, &none, &none, &json!({}), |_| Err("HTTP_500".into())).is_err());
        // Nobody graded this page: only the same red letter over the same crossed-out one.
        let page = r#"{"2":{"first":"A","final":"C","colour":"红"},"3":{"first":"B","final":"D","colour":"黑"},"21":{"first":"","final":"A","colour":"红"},"31":{"first":"B","final":""}}"#;
        assert_eq!(agreed(&numbers, &numbers, &none, &json!({"3":"D"}), |_| Ok(page.to_owned())).unwrap().0, json!({"2":"C"}));
        let mut reads = 0;
        let plain = r#"{"2":{"first":"A","final":""},"3":{"first":"B","final":"D","colour":"黑"}}"#;
        let seen = agreed(&numbers, &numbers, &none, &json!({"3":"D"}), |_| { reads += 1; Ok(plain.to_owned()) }).unwrap().0;
        assert_eq!((seen, reads), (json!({}), 1), "one reading is enough when it finds nothing red");
        let task = json!({"type":"阅读理解","material":"Passage 9"});
        let sent = messages(&numbers, &task, json!([{"type":"text","text":""},{"type":"image_url"}]));
        assert_eq!(sent[1]["content"][0]["text"], "题型：阅读理解。所在篇目：Passage 9。只读这一篇的这些题：2、3、21、31");
        assert!(SYSTEM.contains("不做题"));
    }

    /// Ticket 903: B in black, crossed out, C beside it in blue. The page had no red on it, and
    /// the answer A went unchallenged in three runs out of six.
    #[test]
    fn fs_verify_046_a_letter_rewritten_with_another_pen_is_a_correction() {
        let page = r#"{"29":{"first":"C","final":"B","colour":"蓝"},"30":{"first":"","final":"B"},"31":{"first":"B","final":"C","colour":"黑"}}"#;
        let numbers: BTreeSet<u32> = [29, 30, 31].into();
        let pen = |first: &str, colour: &str, last: &str, other: &str| json!({"first":first,"first_colour":colour,"final":last,"final_colour":other}).to_string();
        let run = |ours: &str, lines: Vec<String>| {
            let (mut pages, mut asked, mut lines) = (0, vec![], lines.into_iter());
            let (firm, seen) = agreed(&numbers, &numbers, &BTreeSet::new(), &json!({"29":"B","30":"B","31":ours}), |look| match look {
                Look::Pages => { pages += 1; Ok(page.to_owned()) }
                Look::Lines(n) => { asked.push(n); lines.next().ok_or_else(|| "HTTP_500".to_owned()) }
            }).unwrap();
            assert_eq!(firm, json!({}));
            (seen, pages, asked)
        };
        let blue = || pen("B", "黑", "C", "蓝色");
        // Only where it contradicts the answer, and only after two looks at those lines.
        assert_eq!(run("A", vec![blue(), blue()]), (json!({"31":"C"}), 1, vec![31, 31]));
        assert_eq!(run("C", vec![]), (json!({}), 1, vec![]));
        // The same pen, the other order, another letter, no second look, no lines to look at.
        for lines in [
            vec![pen("B", "黑", "C", "灰")],
            vec![pen("B", "蓝", "C", "蓝")],
            vec![pen("C", "黑", "B", "蓝")],
            vec![blue(), pen("B", "黑", "D", "蓝")],
            vec![blue(), pen("B", "黑", "", "")],
            vec![blue()],
            vec![],
        ] {
            assert_eq!(run("A", lines.clone()).0, json!({}), "{lines:?}");
        }
        // Disputed by another reading, such a letter is no firmer: changed with the same pen it
        // proves nothing, with another pen it is an opinion. One that is our answer settles it,
        // and so does a red one.
        let one: BTreeSet<u32> = [31].into();
        let none = BTreeSet::new();
        let read = |ours: &str, colour: &str, pen: &str| {
            let page = json!({"31":{"first":"B","final":"C","colour":colour}}).to_string();
            let lines = json!({"first":"B","first_colour":"黑","final":"C","final_colour":pen}).to_string();
            agreed(&one, &none, &one, &json!({"31":ours}), |look| Ok(match look { Look::Pages => page.clone(), Look::Lines(_) => lines.clone() })).unwrap()
        };
        assert_eq!(read("A", "黑", "黑"), (json!({}), json!({})));
        assert_eq!(read("A", "蓝", "蓝"), (json!({}), json!({"31":"C"})));
        assert_eq!(read("C", "黑", "黑"), (json!({"31":"C"}), json!({})));
        assert_eq!(read("A", "红", "红"), (json!({"31":"C"}), json!({})));
        // Firm only where the print alone, solved twice, gives that letter too.
        let solve = |replies: &[Result<&str, &str>]| {
            let mut left = replies.iter();
            let firm = confirmed(&json!({"31":"C"}), |n| {
                assert_eq!(n, 31);
                left.next().unwrap().map(str::to_owned).map_err(str::to_owned)
            });
            (firm, left.len())
        };
        assert_eq!(solve(&[Ok(r#"{"31":"C"}"#), Ok(r#"答案 {"31":"C"}"#)]), (json!({"31":"C"}), 0));
        assert_eq!(solve(&[Ok(r#"{"31":"A"}"#), Ok("")]), (json!({}), 1));
        assert_eq!(solve(&[Ok(r#"{"31":"C"}"#), Ok(r#"{"31":"A"}"#)]).0, json!({}));
        assert_eq!(solve(&[Ok(r#"{"31":"C"}"#), Err("HTTP_500")]).0, json!({}));
        assert_eq!(solve(&[Ok(r#"{"29":"C"}"#), Ok("")]).0, json!({}));
        // Settled by the photo, or already the answer of another blank: not solved again.
        let (pens, chosen) = (json!({"36":"C","38":"D"}), json!({"36":"A","37":"C","38":"B"}));
        let ask = |disputes: Value, kind: &str| {
            let mut left = pens.clone();
            let alone = to_solve(&mut left, &disputes, kind, &chosen);
            (left, alone)
        };
        assert_eq!(ask(json!({}), "七选五"), (pens.clone(), json!({"38":"D"})));
        assert_eq!(ask(json!({}), "阅读理解"), (pens.clone(), pens.clone()));
        let settled = json!({"36":{"letter":"C","picture":true,"direct":true},"38":{"letter":"D"}});
        assert_eq!(ask(settled, "阅读理解"), (json!({"38":"D"}), json!({"38":"D"})));
        let sent = fresh_messages(31, "A sea cow was eaten.");
        assert!(sent[1]["content"].as_str().unwrap().ends_with("eaten.\n\n只答第 31 题。"));
        // What the student wrote into the print goes; the print stays.
        let clean = |stem: &str, option: &str, passage: &str| {
            let item = unwritten(&json!({"stem":stem,"options":{"A":option,"B":"Vitamin C"},"passage":passage}));
            (s(&item["stem"]).to_owned(), s(&item["options"]["A"]).to_owned(), s(&item["passage"]).to_owned(), s(&item["options"]["B"]).to_owned())
        };
        for (stem, option, passage, want) in [
            ("What is the best title? BC", "A clue. D", "It is old. A new one came.", ("What is the best title?", "A clue.", "It is old. A new one came.")),
            ("The word \"it\" refers to ______. BC", "Crisis AC", "____ BC They also help.", ("The word \"it\" refers to ______.", "Crisis", "____ They also help.")),
            ("C What can we learn", "He left. 17 C", "Read more. 37 F\nIt works. ____ A Then rest.", ("What can we learn", "He left.", "Read more. 37\nIt works. ____ Then rest.")),
            // Not a year, a time or a price.
            ("It dates from 221 BC", "At 10:30 C", "In 55 BC Julius came.", ("It dates from 221 BC", "At 10:30 C", "In 55 BC Julius came.")),
            ("A study shows that", "Plan B", "In 2010 A was first.", ("A study shows that", "Plan B", "In 2010 A was first.")),
        ] {
            let (a, b, c, other) = clean(stem, option, passage);
            assert_eq!((a.as_str(), b.as_str(), c.as_str(), other.as_str()), (want.0, want.1, want.2, "Vitamin C"));
        }
        assert!(pen_messages(31, json!({"type":"image_url"}))[1]["content"][0]["text"] == "题号：31");
    }
}
