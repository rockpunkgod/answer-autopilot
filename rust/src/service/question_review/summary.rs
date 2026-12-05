use super::{re, rx};
use std::collections::{HashMap, HashSet};
fn prefix(s: &str, end: usize, n: usize) -> (usize, &str) {
    let idx = s[..end]
        .char_indices()
        .rev()
        .take(n)
        .last()
        .map(|(i, _)| i)
        .unwrap_or(end);
    (idx, &s[idx..end])
}
fn part_end(s: &str, start: usize, n: usize) -> &str {
    let end = s[start..]
        .char_indices()
        .nth(n)
        .map(|(i, _)| start + i)
        .unwrap_or(s.len());
    &s[start..end]
}
fn yes(pattern: &str, s: &str) -> bool {
    rx(pattern).is_match(s).unwrap_or(false)
}
pub(crate) fn affirmed(s: &str, a: usize, b: usize) -> bool {
    let left = prefix(s, a, 28)
        .1
        .rsplit(['。', '！', '？', '；', ';', ',', '，', '\n'])
        .next()
        .unwrap_or("");
    let right = part_end(s, b, 65);
    if re("WRONG_BEFORE").is_match(left).unwrap_or(false)
        || re("WRONG_AFTER").is_match(right).unwrap_or(false)
        || yes(r"^\s*(?:项\s*)?(?:选错了|是我选错的)", right)
        || yes(r"^[^。；;，,！？?\n]{0,45}[？?]", right)
    {
        return false;
    }
    let clause = right
        .split(['。', '！', '？', '；', ';', ',', '，', '\n'])
        .next()
        .unwrap_or("");
    !yes(
        "排除|排掉|不成立|不正确|不合适|不是答案|是错的|没有依据|说反了|说不通",
        clause,
    )
}
pub(crate) fn conclusions(parts: &[String], keys: &[&str]) -> Vec<String> {
    conclusions_for(parts, keys, None)
}
/// With `own`, a choice written right after another question's number, as in
/// "因此37填B，38填C", belongs to that other question (AA-048).
fn conclusions_for(parts: &[String], keys: &[&str], own: Option<&str>) -> Vec<String> {
    let mut out = vec![];
    for p in parts {
        for k in keys {
            for m in re(k).captures_iter(p).flatten() {
                let span = m.get(0).unwrap();
                // Scoped numbers such as "巩固36" compare by their digits.
                if let Some(n) = own
                    && let Ok(Some(c)) = rx(r"(\d{1,3})\s*(?:题|空)?\s*(?:要|应该?|就|则|还是)?\s*$")
                        .captures(prefix(p, span.start(), 8).1)
                    && c[1] != *n.chars().filter(char::is_ascii_digit).collect::<String>()
                {
                    continue;
                }
                // "B可以成立，但C更贴切" does not settle on B.
                if *k == "ACCEPTED"
                    && m[0].contains("可以成立")
                    && yes(r"^[^。；;！？?\n]{0,4}[，,]\s*(?:但|不过|可是)", &p[span.end()..])
                {
                    continue;
                }
                // "A项说…" describes option A rather than concluding it.
                if affirmed(p, span.start(), span.end())
                    && !(*k == "INFERRED"
                        && yes(
                            r"^\s*(?:项)?(?:说(?!得|对了|法)|问|讨论的是|对不上|却说|却把|反而说)",
                            &p[span.end()..],
                        ))
                {
                    out.push(m[1].into())
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod correction_tests {
    use super::*;

    #[test]
    fn an_explicitly_withdrawn_choice_is_not_a_conclusion() {
        let body = ["第23题答案是 D，我上一轮选 B 选错了，现在更正。".to_owned()];
        assert_eq!(conclusions(&body, &["PICK"]), vec!["D"]);
    }
}
fn phrase(w: &str) -> String {
    w.split(' ')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(r"\s+")
}
pub(crate) fn answer_words(part: &str, w: &str) -> bool {
    let p = rx(&format!(r"(?i)(?<![A-Za-z]){}(?![A-Za-z])", phrase(w)));
    for m in p.find_iter(part).flatten() {
        let (start, before) = prefix(part, m.start(), 30);
        if let Ok(Some(g)) =
            rx(r"(?:填|用)(?:定冠词|不定冠词|副词|形容词|名词|代词|介词)\s*$").find(before)
        {
            let contrast = rx(r"^\s*[，,]\s*不能只填\s+([a-zA-Z]+)\b")
                .captures(&part[m.end()..])
                .ok()
                .flatten();
            let clause = if contrast
                .as_ref()
                .is_some_and(|c| c[1].to_lowercase() != w.to_lowercase())
            {
                &part[..m.end()]
            } else {
                part
            };
            if affirmed(clause, start + g.start(), m.end()) {
                return true;
            }
        }
        let cue = rx(
            r"(?:所以(?:应为|是)?|选(?:择)?|填(?:入|的是)?|答案(?:是|为)?|应(?:该)?用|用(?:[\u4e00-\u9fff]{1,8}(?:式|形|词|时|级))?[，,]?|只有|就是|是|变成?|加\s*[A-Za-z-]+\s*成)\s*$",
        );
        if let Ok(Some(g)) = cue.find(before)
        {
            // A rejected *different* fill word after a comma does not
            // withdraw the answer immediately before the comma.
            let contrast = rx(r"^\s*[，,]\s*不能(?:再|只)?填\s+([a-zA-Z]+)\b")
                .captures(&part[m.end()..]).ok().flatten();
            let clause = if w.bytes().all(|b| b.is_ascii_alphabetic())
                && contrast.as_ref().is_some_and(|c| c[1].to_lowercase() != w.to_lowercase())
            {
                &part[..m.end()]
            } else {
                part
            };
            if affirmed(clause, start + g.start(), m.end()) {
                return true;
            }
        }
    }
    false
}
fn explained(part: &str, l: &str, w: &str) -> bool {
    if w.is_empty() {
        return false;
    }
    let w = phrase(w);
    for sent in part.split(['。', '！', '？', '；', ';', '\n']) {
        if yes(&format!(r"[，,]\s*都不如\s*{l}\s+(?i:{w})\s*$"), sent)
            && !yes("并非|不能说|假如|如果|是否|难道", sent)
        {
            return true;
        }
        if yes(
            &format!(r"(?<![A-Za-z]){l}\s+(?i:{w})\s*[\u4e00-\u9fff]{{0,4}}最合(?:适)?\s*$"),
            sent,
        ) && !yes("并非|不是|不能说|并不", sent)
        {
            return true;
        }
        if let Ok(Some(c))=rx(&format!(r"(?<![A-Za-z]){l}\s*(?:项)?里(?:面)?的\s*([A-Za-z]+(?:\s+[A-Za-z]+)+)\s*就是这句话的同义改写")).captures(sent)
            &&w.replace(r"\s+"," ").to_lowercase().starts_with(&(c[1].to_lowercase()+" ")){return true}
        if let Ok(Some(m))=rx(&format!(r"(?<![A-Za-z]){l}\s*(?:项)?(?:的|说|写|列的是[^。；，]{{0,15}}[，,])?\s*(?i:{w})(?![A-Za-z])")).find(sent){
            if !yes("排[除掉]|但|可是|不对|不合|对不上|没有依据|不成立|正相反|多加|多说",sent)&&yes("正(?:好|是|接住)|对得上|担得起|最顺|确实符合|能接住",&sent[m.end()..]){return true}
        }
    }
    false
}
fn stated(parts: &[String], l: &str, w: &str) -> bool {
    if w.is_empty() {
        return false;
    }
    if !l.is_empty()&&parts.iter().any(|p|yes(&format!(r"(?:排[除掉]|(?:不(?:该|应|能|要)?|误|错)选)\s*{l}(?![A-Za-z])|(?<![A-Za-z]){l}\s*(?:项)?(?:错误|不成立|不对|有误)"),p)){return false}
    parts
        .iter()
        .any(|p| answer_words(p, w) || (!l.is_empty() && explained(p, l, w)))
}
fn alternatives(parts: &[String], w: &str) -> bool {
    let mut accepted = HashSet::new();
    for part in parts {
        for m in rx(r"(?<![A-Za-z])([A-Za-z]+)\s*(?:和|与|或|/)\s*([A-Za-z]+)\s*(?:(?:两(?:者|个))?都(?:成立|行|可以|可用|正确)|[，,]?\s*(?:两可|均可))(?![A-Za-z])").captures_iter(part).flatten(){
        let span=m.get(0).unwrap();let left=part[..span.start()].rsplit(['。','！','？','；',';',',','，','\n']).next().unwrap_or("");
        if !yes("并非|不能说|不能认为|并不意味着|假设|如果|是否",left)&&affirmed(part,span.start(),span.end()){accepted.extend([m[1].to_lowercase(),m[2].to_lowercase()]);}
    }
    }
    w.split('/').all(|form| {
        accepted.contains(&form.to_lowercase()) || parts.iter().any(|p| answer_words(p, form))
    })
}
pub(crate) fn sections(body: &str, keys: &HashSet<String>) -> HashMap<String, Vec<String>> {
    let mut marks = vec![];
    for m in re("BODY_NUMBER").captures_iter(body).flatten() {
        let p = m.get(0).unwrap();
        marks.push((
            p.start(),
            p.end(),
            format!("{}{}", m.get(1).map(|m| m.as_str()).unwrap_or(""), &m[2]),
        ))
    }
    for m in re("TOPIC_NUMBER").captures_iter(body).flatten() {
        let p = m.get(1).unwrap();
        marks.push((p.start(), p.end(), p.as_str().into()))
    }
    // Explicitly named blank in a conclusion ("这一空是 12，选…")
    // or a paragraph that starts by addressing the student's numbered question.
    for m in rx(r"(?m)(?:这(?:一|个)空是\s*|^\s*)(\d{1,3})(?!\d)(?=\s*(?:[，,]\s*(?:选|填)|你(?:抓|说|问|提)))").captures_iter(body).flatten() {
        let p = m.get(1).unwrap();
        marks.push((p.start(),p.end(),p.as_str().into()));
    }
    marks.sort();
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if marks.is_empty() && keys.len() == 1 {
        return HashMap::from([(keys.iter().next().unwrap().clone(), vec![body.into()])]);
    }
    for (i, (start, end, key)) in marks.iter().enumerate() {
        if !keys.contains(key) {
            continue;
        }
        let stop = marks.get(i + 1).map(|m| m.0).unwrap_or(body.len());
        if stop <= *end {
            continue;
        }
        let tail = prefix(body, *start, 10).1.trim_end();
        let pre = re("WRONG_BEFORE")
            .find(tail)
            .ok()
            .flatten()
            .map(|m| m.as_str())
            .unwrap_or("");
        let part = format!("{pre}{}", &body[*end..stop]);
        out.entry(key.into()).or_default().push(part.clone());
        if i > 0
            && marks[i - 1].1 <= *start
            && matches!(body[marks[i - 1].1..*start].trim(), "和" | "与")
            && part.starts_with("是同一个")
        {
            out.entry(marks[i - 1].2.clone()).or_default().push(part);
        }
    }
    out
}

fn numbered_ordinals(body: &str) -> String {
    // Only ordinals explicitly naming a question/blank; never turn English
    // text, paragraph numbers or arbitrary quantities into question markers.
    let ordinals = rx(r"第([一二三四五六七八九十]{1,3})(?=\s*[空题])");
    let digit = |c: char| "一二三四五六七八九".chars().position(|x| x == c).map(|i| i + 1);
    ordinals.replace_all(body, |c: &fancy_regex::Captures<'_>| {
        let n = &c[1];
        let parsed = if let Some((a,b)) = n.split_once('十') {
            let tens = if a.is_empty() { Some(1) } else if a.chars().count() == 1 { a.chars().next().and_then(digit) } else { None };
            let ones = if b.is_empty() { Some(0) } else if b.chars().count() == 1 { b.chars().next().and_then(digit) } else { None };
            tens.zip(ones).map(|(t,o)| t*10+o)
        } else if n.chars().count() == 1 {
            n.chars().next().and_then(digit)
        } else { None };
        parsed.map_or_else(|| c[0].to_owned(), |n| format!("第{n}"))
    }).into_owned()
}
fn blocks(body: &str, summary: &str) -> Vec<(String, String)> {
    let head = rx("【([^】]+)】");
    let all = head.captures_iter(summary).flatten().collect::<Vec<_>>();
    if all.len() > 1 && summary[..all[0].get(0).unwrap().start()].trim().is_empty() {
        let mut out = vec![];
        let mut start = 0;
        let change = r"(?:接下来|接着|下面|现在|然后)(?:来)?(?:看|讲)\s*";
        for i in 1..all.len() {
            let rest = &body[start..];
            let name = all[i][1].split([':', '：']).next().unwrap().trim();
            let mut offsets: Vec<_> = rx(&format!("{change}{}", regex::escape(name)))
                .find_iter(rest)
                .flatten()
                .map(|m| m.start())
                .collect();
            if offsets.is_empty()
                && let Some((short, _)) = name.split_once(['/', '／'])
                && !short.trim().is_empty()
                && all.iter().filter(|h| h[1].contains(short.trim())).count() == 1
            {
                offsets = rx(&format!(
                    "{change}{}\\s*这(?:一)?篇",
                    regex::escape(short.trim())
                ))
                .find_iter(rest)
                .flatten()
                .map(|m| m.start())
                .collect();
            }
            if offsets.is_empty() {
                offsets = rx(&format!(
                    r"{change}([\u4e00-\u9fff]{{3,20}}?)这(?:份|张)(?:卷子|试卷)"
                ))
                .captures_iter(rest)
                .flatten()
                .filter(|m| {
                    name.starts_with(&m[1])
                        && all.iter().filter(|h| h[1].contains(&m[1])).count() == 1
                })
                .map(|m| m.get(0).unwrap().start())
                .collect();
            }
            if offsets.len() != 1 {
                out.clear();
                break;
            }
            let cut = start + offsets[0];
            let subtotal =
                &summary[all[i - 1].get(0).unwrap().end()..all[i].get(0).unwrap().start()];
            out.push((body[start..cut].into(), subtotal.into()));
            start = cut;
        }
        if !out.is_empty() {
            out.push((
                body[start..].into(),
                summary[all.last().unwrap().get(0).unwrap().end()..].into(),
            ));
            return out;
        }
    }
    vec![(
        body.into(),
        rx("【[^】]*】").replace_all(summary, "").into_owned(),
    )]
}
/// The fill word of a summary naming exactly one blank that has no printed number, such as
/// "… 空 which/that". Anything else is left to the numbered parser.
fn unnumbered_blank(subtotal: &str) -> Option<String> {
    let word = r"[A-Za-z][A-Za-z'-]*(?: [A-Za-z][A-Za-z'-]*){0,3}";
    let found = rx(&format!(
        r"(?:^|[\s，,；;：:])(?:本|该|这一?)?空\s*[:：]?\s*({word}(?:\s*/\s*{word})*)\s*[。.；;]?\s*$"
    ))
    .captures(subtotal.trim())
    .ok()
    .flatten()?;
    let blanks = rx(r"(?:本|该|这一?)?空\s*[:：]?\s*[A-Za-z]")
        .find_iter(subtotal)
        .flatten()
        .count();
    (blanks == 1).then(|| {
        found[1]
            .split('/')
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("/")
    })
}
pub fn check_summary(body: &str, summary: &str, writing: bool) -> String {
    let sum = summary.trim();
    if sum.is_empty() {
        return "缺少汇总，无法核对".into();
    }
    if yes(r"^[无無]\s*[。.]?$", sum)
        || (writing
            && yes(
                r"^(?:第\d+部分\s*)?(?:应用文|读后续写|作文其他)?\s*[:：]?\s*无(?:[（(][^()（）\n]*[）)])?\s*[。.]?$",
                sum,
            ))
    {
        return "无题号答案（写作或方法类）".into();
    }
    let (mut problems, mut done, mut pending) = (vec![], vec![], vec![]);
    let mut count = 0;
    for (exp, subtotal) in blocks(body, sum) {
        let items =
            crate::segments::summary_items(&subtotal, true, false, true).unwrap_or_default();
        let numbered = numbered_ordinals(&exp);
        let pairs=rx(r"(?<![A-Za-z])([A-G])\s*归\s*(?:第\s*)?(\d{1,3})(?!\d)(?:\s*题)?(?=\s*[，,。；;！？?!\n]|\s*$)").replace_all(&numbered,"第${2}题选${1}");
        let pairs = rx(r"这(?:一)?题落在\s*([A-G])(?![A-Za-z])").replace_all(&pairs, "选${1}");
        let sections = sections(&pairs, &items.iter().map(|(n, _, _)| n.clone()).collect());
        if items.is_empty()
            && let Some(w) = unnumbered_blank(&subtotal)
        {
            // A single blank printed without a number (AA-046): check the fill word against the
            // whole explanation of this block, with the same rules as a numbered blank.
            count += 1;
            let whole = [pairs.to_string()];
            if if w.contains('/') {
                alternatives(&whole, &w)
            } else {
                stated(&whole, "", &w)
            } {
                done.push(format!("空 {w}"));
            } else {
                problems.push(format!("空 {w}"));
            }
            continue;
        }
        for (n, l, w) in &items {
            count += 1;
            let parts = if items.iter().filter(|(p, _, _)| p == n).count() == 1 {
                sections.get(n).map(Vec::as_slice).unwrap_or(&[])
            } else {
                &[]
            };
            if w == "待定" {
                pending.push(n.clone());
                continue;
            }
            let mut explicit = if l.is_empty() {
                vec![]
            } else {
                conclusions_for(parts, &["PICK", "NUMBERED_LANDING"], Some(n))
            };
            if !l.is_empty() && explicit.is_empty() {
                explicit = conclusions_for(parts, &["ACCEPTED", "INFERRED"], Some(n))
            }
            if explicit.iter().any(|v| v != l) {
                let mut unique = vec![];
                for v in explicit {
                    if !unique.contains(&v) {
                        unique.push(v)
                    }
                }
                problems.push(format!("第{n}题正文选{}，汇总选{l}", unique.join("、")));
                continue;
            }
            if !explicit.is_empty()
                || if l.is_empty() && w.contains('/') {
                    alternatives(parts, w)
                } else {
                    stated(parts, l, w)
                }
            {
                done.push(format!(
                    "{n}{l}{}",
                    if !w.is_empty() && l.is_empty() {
                        format!(" {w}")
                    } else {
                        String::new()
                    }
                ));
            } else {
                problems.push(format!("第{n}题 {l} {w}").trim().into());
            }
        }
    }
    if count == 0 {
        // A writing task's summary is a score or "无" under its own label; with no numbered
        // answer there is nothing to cross-check (AA-048).
        if writing {
            return "无题号答案（写作或方法类）".into();
        }
        return format!(
            "汇总格式无法识别：{}",
            sum.chars().take(40).collect::<String>()
        );
    }
    let mut notes = vec![];
    if !problems.is_empty() {
        notes.push(format!("讲解里没有对应结论：{}", problems.join("；")))
    }
    if !pending.is_empty() {
        notes.push(format!("仍待定：第{}题", pending.join("、")))
    }
    if notes.is_empty() {
        format!("讲解与汇总相符：{}", done.join("，"))
    } else {
        notes.join("；")
    }
}
