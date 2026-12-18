//! Read the letter a student wrote over a crossed-out answer. The grading pass
//! often takes the crossed-out letter, a tick or a neighbour's mark for the
//! correction: of nine corrections that contradicted our answer, seven were such
//! misreadings. Two readings of the page that agree were right 39 times out of 39
//! (AA-194), so only those may overrule an explanation or clear it.
use super::*;

const SYSTEM: &str = include_str!("../../resources/red_marks.txt");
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
/// crossed-out one counts; a student may also have changed an answer before marking.
pub fn agreed(numbers: &BTreeSet<u32>, unread: &BTreeSet<u32>, mut read: impl FnMut() -> Result<String, String>) -> Result<Value, String> {
    let a = parse(&read()?, numbers);
    // A second reading can only confirm. With no correction to check and no red
    // rewriting found by the first, it would change nothing.
    let candidate = |n: &u32| a.get(n).is_some_and(|x| x.2 && x.0 != NONE && !x.1.is_empty() && x.1 != x.0);
    if numbers.iter().all(|n| unread.contains(n) && !candidate(n)) {
        return Ok(json!({}));
    }
    let b = parse(&read()?, numbers);
    let mut out = json!({});
    for n in numbers {
        let same = a.get(n).zip(b.get(n)).filter(|(x, y)| x.0 == y.0);
        let letter = same.map_or("", |(x, _)| x.0.as_str());
        if !unread.contains(n) {
            out[n.to_string()] = letter.into();
        } else if let Some((x, y)) = same.filter(|(x, y)| x == y && x.2 && x.0 != NONE && !x.1.is_empty() && x.1 != x.0) {
            let _ = y;
            out[n.to_string()] = x.0.as_str().into();
        }
    }
    Ok(out)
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
        let seen = agreed(&numbers, &none, || Ok(replies.next().unwrap().to_owned())).unwrap();
        assert_eq!(seen, json!({"2":"C","3":NONE,"21":"","31":""}));
        assert!(agreed(&numbers, &none, || Err("HTTP_500".into())).is_err());
        // Nobody graded this page: only the same red letter over the same crossed-out one.
        let page = r#"{"2":{"first":"A","final":"C","colour":"红"},"3":{"first":"B","final":"D","colour":"黑"},"21":{"first":"","final":"A","colour":"红"},"31":{"first":"B","final":""}}"#;
        assert_eq!(agreed(&numbers, &numbers, || Ok(page.to_owned())).unwrap(), json!({"2":"C"}));
        let mut reads = 0;
        let plain = r#"{"2":{"first":"A","final":""},"3":{"first":"B","final":"D","colour":"黑"}}"#;
        let seen = agreed(&numbers, &numbers, || { reads += 1; Ok(plain.to_owned()) }).unwrap();
        assert_eq!((seen, reads), (json!({}), 1), "one reading is enough when it finds nothing red");
        let task = json!({"type":"阅读理解","material":"Passage 9"});
        let sent = messages(&numbers, &task, json!([{"type":"text","text":""},{"type":"image_url"}]));
        assert_eq!(sent[1]["content"][0]["text"], "题型：阅读理解。所在篇目：Passage 9。只读这一篇的这些题：2、3、21、31");
        assert!(SYSTEM.contains("不做题"));
    }
}
