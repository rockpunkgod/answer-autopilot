//! Compare a draft's claimed blank boundaries to the printed words tied to that blank.
use super::*;
use crate::brain::blanks::SHEETS;
use std::collections::{HashMap, HashSet};
pub(super) const WORD: &str = r"[A-Za-z]+(?:['’-][A-Za-z]+)*";
const SECTION: &str = r"^[\s*#【（(]*(?:先看|再看|接着看|最后看|来看|回到)?\s*第?\s*(\d{1,3})(?=空|题|[、，。.,:：)）\s]|看|先|这里)";
pub(super) fn reviewed(n: &str, anchor: &Value) -> Option<&'static Value> {
    if !truthy(&anchor["verified"]) {
        return None;
    }
    let sheet = list(&SHEETS).iter().find(|row| row["photo"] == anchor["photo"])?;
    let row = sheet["blanks"].get(n)?.as_array()?;
    (row.as_slice()
        == [
            anchor["before"].clone(),
            anchor["after"].clone(),
            anchor["hint"].clone(),
        ])
    .then(|| sheet["reviewed_explanations"].get(n))
    .flatten()
}
pub(super) fn sentences(n: &str, a: &Value) -> String {
    format!(
        "{} 〔第{n}空〕 {}",
        s(a, "before").replace("___", "〔另一空〕"),
        s(a, "after").replace("___", "〔另一空〕")
    )
}
pub fn paragraphs(body: &str) -> HashMap<String, String> {
    let boundary = rx(r"\n+|(?<=[。！？])(?=(?:第\s*\d+\s*[空题]|再答\d+))");
    let mut current = None;
    let mut by_number = HashMap::<String, Vec<&str>>::new();
    for p in boundary.split(body).flatten() {
        for pattern in [
            SECTION,
            r"^(?:再答|先讲|接着讲|最后讲)\s*第?\s*(\d{1,3})",
            r"(?:^|[。！？；，]\s*)(\d{1,3})\s*(?:空在|空填|就是第一个|这个空)",
            r"(?:^|[。！？]\s*)(?:先看|再看|然后是|再回头做有提示词的)\s*第?\s*(\d{1,3})(?=\s*(?:[。！，,：:]|空|题))",
            r"第\s*(\d{1,3})\s*[空题][。！]?\s*\z",
        ] {
            if let Ok(Some(m)) = rx(pattern).captures(p) {
                current = Some(m[1].to_owned());
                break;
            }
        }
        if let Some(n) = &current
            && !p.trim().is_empty()
        {
            by_number.entry(n.clone()).or_default().push(p);
        }
    }
    by_number
        .into_iter()
        .map(|(n, ps)| (n, ps.join("\n\n")))
        .collect()
}
fn phrase_here(phrase: &str, excerpt: &str) -> bool {
    const COMMON: &str = " that this these those have having been were will would could should must with into onto from than their them they your there when which where what only more also ";
    let tokens = |s: &str| {
        words(WORD, s)
            .into_iter()
            .filter(|w| w.len() >= 4 && !COMMON.contains(&format!(" {w} ")))
            .collect::<Vec<_>>()
    };
    let wanted = tokens(phrase);
    let printed = tokens(excerpt);
    if printed.len() < 2 || wanted.iter().collect::<HashSet<_>>().len() < 2 {
        return false;
    }
    let same = |x: &str, y: &str| {
        let (short, long) = if x.len() <= y.len() { (x, y) } else { (y, x) };
        x == y || short.len() >= 4 && long.starts_with(short) && short.len() * 3 >= long.len() * 2
    };
    printed.iter().enumerate().any(|(i, w)| {
        if !same(w, &wanted[0]) {
            return false;
        }
        let (mut count, mut length, mut last) = (1, w.len(), i);
        for target in &wanted[1..] {
            let Some(hit) =
                (last + 1..(last + 4).min(printed.len())).find(|i| same(target, &printed[*i]))
            else {
                break;
            };
            count += 1;
            length += target.len().min(printed[hit].len());
            last = hit;
        }
        count >= 2 && count * 3 >= wanted.len() * 2 && length >= 10
    })
}
pub fn quotes(body: &str, anchors: &Value) -> Value {
    let photo = rx(&format!(
        r#"空([前后])(?:面|边)?(?:的(?:原文|原句|词组))?(?:是|为|紧跟着?的是|紧接着?的是|\s+)\s*[:：]?\s*["“‘「]?({WORD}(?:[ \t]+{WORD}){{0,15}})"#
    ));
    let section = rx(SECTION);
    let mut result = json!({});
    for p in body.lines() {
        let Ok(Some(h)) = section.captures(p) else {
            continue;
        };
        let n = &h[1];
        let Some(anchor) = anchors.get(n) else {
            continue;
        };
        if !truthy(&anchor["verified"]) && !truthy(&anchor["corroborated"]) {
            continue;
        }
        let id = n.parse::<i32>().unwrap_or(-1);
        for m in photo.captures_iter(p).flatten() {
            let span = m.get(0).unwrap();
            let pref = &p[h.get(0).unwrap().end().min(span.start())..span.start()];
            let pointed = rx(r"第?\s*(\d{1,3})\s*[空题]");
            if pointed
                .captures_iter(pref)
                .flatten()
                .last()
                .is_some_and(|x| &x[1] != n)
                || yes(
                    r"(?:误以为|误认为|错以为|假设|不能说|有人说|如果|误把)(?:这个|这道题的)?\s*\z",
                    pref,
                )
                || yes(r#"^["”’」]?\s*(?:的说法)?(?:不对|错了|有误|不成立)"#, &p[span.end()..])
            {
                continue;
            }
            let side = if &m[1] == "前" { "before" } else { "after" };
            let quote = &m[2];
            let printed = s(anchor, side);
            if phrase_here(quote, printed) {
                continue;
            }
            if side == "after" && truthy(&anchor["verified"]) {
                let cited = words(WORD, quote);
                let edge = words(WORD, printed);
                const FUNCTION_WORDS: &str = " the a an of to by in on at for and but or that which it he she they we you i is are was were ";
                let mut distinct = cited
                    .iter()
                    .take(4)
                    .filter(|word| !FUNCTION_WORDS.contains(&format!(" {word} ")))
                    .peekable();
                if cited.len() >= 2
                    && edge.len() >= 4
                    && distinct.peek().is_some()
                    && distinct.all(|word| !edge.contains(word))
                {
                    result[n] = format!(
                        "第{n}空的讲解把“{quote}”当作空后原文；按已定位的横线，空后实际是 {printed}。"
                    ).into();
                    break;
                }
            }
            let other = anchors
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, v)| {
                    k.parse::<i32>().is_ok_and(|i| i.abs_diff(id) > 1)
                        && phrase_here(quote, s(v, side))
                })
                .collect::<Vec<_>>();
            if let [(num, _)] = other.as_slice() {
                result[n]=format!("第{n}空的讲解把“{quote}”作为空{}原文；这段文字出现在第{num}空附近，需按原图核对所问空号。",&m[1]).into();
                break;
            }
        }
    }
    result
}
fn row_conflict(row: &Value, prose: &str, answer: &str, hint: &str) -> Option<&'static str> {
    let after = s(row, "after");
    match s(row, "row_source") {
        "hint"
            if matches!(hint, "we" | "they" | "i" | "he" | "she" | "you" | "it")
                && matches!(answer, "the" | "a" | "an") =>
        {
            Some("括号里有代词提示，讲解却填了冠词。")
        }
        "article" => {
            let mut words = after.split_whitespace();
            let article = words.next()?.to_ascii_lowercase();
            let next = words.next()?.trim_end_matches(['.', ',']);
            (matches!(article.as_str(), "a" | "an" | "the")
                && !next.is_empty()
                && !yes(
                    &format!(r#"(?i)(?:原文|原句|题干|前面|横线后|空后|原本|本来|已(?:经)?)(?:中|里|就|已|经|本来|原本|已经|给出|自带|有|给|印|写|带|了|着|是|\s){{1,9}}["“‘「『']?\s*(?:{article}\b|(?:不定|定)?冠词)"#),
                    prose,
                )
                && yes(
                    &format!(
                        r"(?i)\b{}\s*前(?:面)?(?:不加|不需要|不用|没有)(?:加|用)?冠词",
                        regex::escape(next)
                    ),
                    prose,
                ))
            .then_some("原图空后有冠词，讲解却说这个词前没有冠词。")
        }
        "detached" => {
            let m=rx(r"(?i)(?:空(?:位)?(?:夹)?在|横线位于)\s*主语\s*([A-Za-z]+)\s*(?:和|与)\s*谓语\s*([A-Za-z]+)").captures(prose).ok()??;
            let left = s(row, "before")
                .split_whitespace()
                .next_back()?
                .trim_end_matches(',');
            let right = after.split_whitespace().next()?;
            (!left.eq_ignore_ascii_case(&m[1]) && !right.eq_ignore_ascii_case(&m[2]))
                .then_some("讲解所指的主语与谓语均不在横线两侧。")
        }
        _ => None,
    }
}

pub fn conflicts(
    body: &str,
    summary: &str,
    anchors: &Value,
    unclear: &HashSet<String>,
) -> Result<Value> {
    let answers = super::answers(summary)?;
    let ps = paragraphs(body);
    let mut notes = quotes(body, anchors);
    let fill_pat = rx(&format!(
        r#"(?:填入|填)\s*[“"]?({WORD}(?:[ \t]+{WORD}){{0,3}})"#
    ));
    let claim_pat = rx(&format!(
        r#"(?<!没有)(?<!不是)(?:提示词\s*(?:是|为)?|括号(?:里|中)?\s*(?:给(?:出)?(?:的是|的|了)?|是|为))\s*[:：]?\s*[“"（(]?({WORD})"#
    ));
    for (n, it) in anchors.as_object().into_iter().flatten() {
        let answer = s(&answers, n).to_lowercase();
        let prose = ps.get(n).map(String::as_str).unwrap_or("");
        let mut fills = vec![answer.clone()];
        for m in fill_pat.captures_iter(prose).flatten() {
            let span = m.get(0).unwrap();
            let before = &prose[..span.start()];
            let left = &before[before.char_indices().rev().nth(5).map_or(0, |p| p.0)..];
            if !yes(
                r"如果|若|不能|不应|不要|错填|原(?:本|来)|你(?:选|想)?|假如|为什么",
                left,
            ) && !yes(
                r#"^[”"]?\s*(?:是错|不对|不正确|会重复|就会|会多|会把)"#,
                &prose[span.end()..],
            ) {
                fills.push(m[1].to_lowercase());
            }
        }
        let right = s(it, "after").trim();
        let before = s(it, "before");
        let hint = s(it, "hint").to_lowercase();
        if let Some(note) = row_conflict(it, prose, &answer, &hint) {
            notes[n] = format!("第{n}空{note} 请按原图定位复核：{}",sentences(n,it)).into();
        }
        let context = s(it, "context");
        let first = rx(&format!("^{WORD}"))
            .find(right)
            .ok()
            .flatten()
            .map(|m| m.as_str().to_lowercase());
        let stem = hint
            .chars()
            .take(3.max(hint.chars().count().saturating_sub(1)))
            .collect::<String>();
        for fill in fills {
            let w = words(WORD, &fill);
            if !hint.is_empty()
                && w.len() >= 2
                && w.last() == first.as_ref()
                && matches!(
                    w.last().map(String::as_str),
                    Some(
                        "about"
                            | "to"
                            | "from"
                            | "for"
                            | "of"
                            | "by"
                            | "with"
                            | "in"
                            | "into"
                            | "on"
                            | "at"
                    )
                )
                && w[..w.len() - 1].iter().any(|x| x.starts_with(&stem))
            {
                notes[n]=format!("第{n}空写成填 {fill}，但紧接横线的印刷文字已是 {right}，请区分空内填写和整句搭配。").into();
                break;
            }
        }
        let missing = unclear.contains(n)
            || answer == "待定"
                && yes(
                    r"看不清|没(?:有)?(?:看清|拍全|读出|识别出来)|(?:整句|完整句子|原句|题面).{0,16}(?:没|缺)|再?拍清楚|补拍|重新拍",
                    prose,
                );
        if missing && (truthy(&it["verified"]) || truthy(&it["corroborated"]) && !hint.is_empty()) {
            notes[n] =
                format!("第{n}空边界已在所选原图或两份 OCR 中定位，按已读到的上下文复核。").into();
        }
        if !truthy(&it["verified"]) {
            continue;
        }
        if !hint.is_empty()
            && (answer == hint || answer == format!("{hint}s"))
            && yes(r"(?i)\bplenty\z", before)
            && yes(r"(?i)^(?:about|for|with|at|on|of)[.!?]\z", right)
        {
            notes[n]=format!("第{n}空代入 {answer} 后是 plenty {answer} {right}，核对 plenty 后的修饰成分及句末介词。").into();
        }
        if let Ok(Some(m)) = claim_pat.captures(prose) {
            let span = m.get(0).unwrap();
            if m[1].to_lowercase() != hint
                && !yes(
                    r"(?:如果|假设|假如|若|误以为|误读为|看错成|不要以为)[^。！？；，,]{0,12}\z",
                    &prose[..span.start()],
                )
                && !yes(
                    r#"^[”"」]?\s*(?:的说法|这种说法)?(?:是错|不对|有误|不准确)"#,
                    &prose[span.end()..],
                )
            {
                let actual = if hint.is_empty() {
                    "横线处没有印刷括号提示词".into()
                } else {
                    format!("印刷提示词是 {hint}")
                };
                notes[n] = format!("第{n}空的讲解使用提示词 {}，该题{actual}。", &m[1]).into();
            }
        }
        if !hint.is_empty()
            && (answer == hint
                || answer == format!("{hint}s")
                || answer == format!("{hint}es")
                || hint
                    .strip_suffix('y')
                    .is_some_and(|h| answer == format!("{h}ies")))
            && yes("一般现在时|现在时第三人称", prose)
            && yes(r"(?i)\bin (?:19|20)\d{2}[.!]", right)
        {
            notes[n] = format!(
                "第{n}空的原句末尾有明确年份：{right} 请核对该处自身的时间、主语与动词关系。"
            )
            .into();
        }
        if let Ok(Some(m)) = rx(r"(?i)\b([a-z]+) together with\z").captures(before)
            && !context.is_empty()
            && matches!(hint.as_str(), "we" | "they" | "you" | "i")
            && matches!(
                answer.as_str(),
                "we" | "us"
                    | "ourselves"
                    | "they"
                    | "them"
                    | "themselves"
                    | "yourself"
                    | "yourselves"
                    | "myself"
            )
            && yes(
                &format!(r"(?i)\b(?:two|both) {}s\b", regex::escape(&m[1])),
                context,
            )
        {
            notes[n] = format!(
                "第{n}空要对齐 {} together with 前后并列的对象。结合本篇印刷原文：{context}",
                &m[1]
            )
            .into();
        }
        let Some(record) = reviewed(n, it) else {
            continue;
        };
        let key = record["answer_key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(s(record, "fill"));
        if !truthy(&record["example"])&&let Ok(Some(m))=rx(&format!(r"(?:^|[。！？\n])\s*第\s*{}\s*[空题]\s*(?:应(?:该)?|要)?填\s*({WORD}(?:[ \t]+{WORD}){{0,3}})\s*(?=[。，,；\n]|\z)",regex::escape(n))).captures(prose)&&!keys::answer_fits(&m[1],key,true)&&!yes(r"^[，,]\s*(?:是错|不对|不正确|不合适|会错|会把|就会)",&prose[m.get(0).unwrap().end()..]){notes[n]=format!("第{n}空正文明确填写 {}，与这处经原图复核的句子结构不符。",&m[1]).into();}
        if s(record, "fill").eq_ignore_ascii_case("where")
            && yes(r"(?i)\bsituation\z", before)
            && (yes(
                r"(?i)(?:^|[。！？\n])\s*(?:这里|本空|这(?:一)?空)?(?:不(?:能|可|该|应该)|不宜)\s*(?:填|用|选)\s*where\s*[。！]",
                prose,
            ) || yes(
                r"(?i)\bwhere\s*(?:只(?:能|可)(?:用于?|修饰|指(?:代)?)|必须(?:要)?(?:是|指(?:代)?))\s*(?:一个)?具体地点",
                prose,
            ) && !yes(r"并非|不是说|不能说|误以为|说法.{0,5}(?:错|不对)", prose))
        {
            notes[n]=format!("第{n}空横线前是 situation，本句的关系副词可回指这种情形；不能以非具体地点排除 where。").into();
        }
        if notes.get(n).is_none()
            && !answer.is_empty()
            && answer != "待定"
            && (!truthy(&record["example"]) && !keys::answer_fits(&answer, key, true)
                || truthy(&record["example"])
                    && answer.ends_with("ed")
                    && hint.is_empty()
                    && yes(&format!(r"(?i)\b{}\b", regex::escape(&answer)), before))
        {
            notes[n] =
                format!("第{n}空的填写 {answer} 与这处经原图复核的句子结构不符，请按该空重查。")
                    .into();
        }
    }
    Ok(notes)
}
