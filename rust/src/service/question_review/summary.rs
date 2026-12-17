use super::{re, rx};
use crate::brain::conclusions::Conclusion;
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
                if own.is_some() && yes(r"^\s*(?:看起来|乍看|初看|似乎|好像)", &p[span.end()..])
                {
                    continue;
                }
                // Scoped numbers such as "巩固36" compare by their digits.
                if let Some(n) = own
                    && let Ok(Some(c)) =
                        rx(r"(\d{1,3})\s*(?:题|空)?\s*(?:要|应该?|就|则|还是)?\s*$")
                            .captures(prefix(p, span.start(), 8).1)
                    && c[1] != *n.chars().filter(char::is_ascii_digit).collect::<String>()
                {
                    continue;
                }
                // "B可以成立，但C更贴切" does not settle on B.
                if *k == "ACCEPTED"
                    && m[0].contains("可以成立")
                    && yes(
                        r"^[^。；;！？?\n]{0,4}[，,]\s*(?:但|不过|可是)",
                        &p[span.end()..],
                    )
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

// Check the whole assertion, including the cue, so a negation or a question
// about the proposed match cannot serve as evidence for the summary.
fn summary_affirmed(part: &str, start: usize, end: usize) -> bool {
    let before = part[..start]
        .rsplit(['。', '！', '？', '；', ';', '，', ',', '\n'])
        .next()
        .unwrap_or("");
    !yes(
        "如果|假如|假设|是否|难道|并非|不是|不能|未必|不一定|不完全|并不|没能|没有|不可能|不代表|看似|似乎|仅仅",
        before,
    ) && affirmed(part, start, end)
}

fn summary_choices(parts: &[String]) -> Vec<String> {
    let mut choices = Vec::new();
    for part in parts {
        for pattern in [
            r"(?:正好对上|正对上|正好对应|直接对应|答案(?:就|最后)?落在|(?:这(?:一|道)?[题空]|答案确实|所以)是|也?就是(?=\s*[A-G]\s*(?:项|的|[，,。；;]|$))|只能是|最后落在)\s*([A-G])(?![A-Za-z])",
            r"(?<![A-Za-z])([A-G])\s*(?:项)?(?:是站得住的|站得住|是对的|能立住|正确|对得上|整句对得上|定(?=[。；，,\s]|$))",
            r"(?:^|(?<=[，,。；;]))\s*([A-G])\s*(?:项)?对(?=[。；，,]|$)",
            r"^\s*(?:落(?:在|到)?|用|接)\s*([A-G])(?=\s*(?:[。；，,]|$))",
            r"(?<![A-Za-z])([A-G])\s*(?:项的?|的|说)\s*[A-Za-z][A-Za-z'-]*(?:[ \t]+[A-Za-z][A-Za-z'-]*){0,18}\s*(?:正(?:好)?(?:接住|对应|对上|覆盖)|(?:正是|就是)(?:这句的|它的)(?:同源替换|概括)|是同源替换|对得上)",
            r"你写\s*([A-G])\s*[，,]\s*是对的",
        ] {
            for m in rx(pattern).captures_iter(part).flatten() {
                let span = m.get(0).unwrap();
                if summary_affirmed(part, span.start(), span.end()) {
                    choices.push(m[1].to_owned());
                }
            }
        }
    }
    choices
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
        if let Ok(Some(g)) = cue.find(before) {
            // A rejected *different* fill word after a comma does not
            // withdraw the answer immediately before the comma.
            let contrast = rx(r"^\s*[，,]\s*不能(?:再|只)?填\s+([a-zA-Z]+)\b")
                .captures(&part[m.end()..])
                .ok()
                .flatten();
            let clause = if w.bytes().all(|b| b.is_ascii_alphabetic())
                && contrast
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
    parts.iter().any(|p| {
        answer_words(p, w) || (!l.is_empty() && explained(p, l, w)) || summary_words(p, w, l)
    })
}

fn summary_words(part: &str, words: &str, letter: &str) -> bool {
    let words = phrase(words);
    let pattern = if letter.is_empty() {
        format!(
            r"(?:(?:合起来|(?:要|用|变成?|保留|填|需要|改成)(?:关系代词|形容词性物主代词|复数|单数|名词|副词|形容词|过去分词|第三人称单数)|空位要)\s*(?i:{words})(?![A-Za-z])|保留\s*(?i:{words})\s*原形|(?<![A-Za-z])(?i:{words})\s*对(?=[。；，,]|$))"
        )
    } else {
        // summary_items retains at most four words. Allow the remainder of a
        // labelled English quotation before the explicit assessment.
        format!(
            r"(?<![A-Za-z])(?:{letter}\s*(?:项)?(?:的|说)?\s*(?i:{words})(?![A-Za-z])(?:[ \t]+[A-Za-z'-]+){{0,18}}\s*(?:就是答案|是对的|对得上|正好(?:对应|接住|覆盖)|正对应|正接这|最接近|对(?=[。；，,]|$))|(?i:{words})(?![A-Za-z])\s*(?:就是答案|最(?:合适?|准|接近))|(?:正好对应|对上|对应|所以定)\s*(?i:{words})(?![A-Za-z]))"
        )
    };
    rx(&pattern)
        .find_iter(part)
        .flatten()
        .any(|m| summary_affirmed(part, m.start(), m.end()))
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
    sections_for(body, keys, None)
}

fn sections_for(
    body: &str,
    keys: &HashSet<String>,
    summary_evidence: Option<&str>,
) -> HashMap<String, Vec<String>> {
    let evidence = summary_evidence.unwrap_or(body);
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
    if summary_evidence.is_some() {
        let landing = rx(
            r"(?<![\dA-Za-z])(?:第\s*)?(\d{1,3})(?!\d)(?=\s*(?:这道题选|(?:落(?:在|到)?|用|接|正好对上|对应|答案就落在)\s*[A-G](?![A-Za-z])))",
        );
        for m in landing.captures_iter(body).flatten() {
            let p = m.get(0).unwrap();
            marks.push((p.start(), p.end(), m[1].into()));
        }
    }
    marks.sort();
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if marks.is_empty() && keys.len() == 1 {
        return HashMap::from([(keys.iter().next().unwrap().clone(), vec![evidence.into()])]);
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
        let part = format!("{pre}{}", &evidence[*end..stop]);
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

// Find question boundaries in the original text, even inside a student's
// proposal. Keep their byte offsets valid in the text checked for conclusions.
fn summary_evidence(body: &str) -> std::borrow::Cow<'_, str> {
    rx(r"(?:你说|你选|你以为|你想|你写成|你填|学生|如果|要是|假如|假设|去找)[^。.!！?？；;，,\n]*")
        .replace_all(body, |c: &fancy_regex::Captures<'_>| "#".repeat(c[0].len()))
}

fn numbered_ordinals(body: &str) -> String {
    // Only ordinals explicitly naming a question/blank; never turn English
    // text, paragraph numbers or arbitrary quantities into question markers.
    let ordinals = rx(r"第([一二三四五六七八九十]{1,3})(?=\s*[空题])");
    let digit = |c: char| {
        "一二三四五六七八九"
            .chars()
            .position(|x| x == c)
            .map(|i| i + 1)
    };
    ordinals
        .replace_all(body, |c: &fancy_regex::Captures<'_>| {
            let n = &c[1];
            let parsed = if let Some((a, b)) = n.split_once('十') {
                let tens = if a.is_empty() {
                    Some(1)
                } else if a.chars().count() == 1 {
                    a.chars().next().and_then(digit)
                } else {
                    None
                };
                let ones = if b.is_empty() {
                    Some(0)
                } else if b.chars().count() == 1 {
                    b.chars().next().and_then(digit)
                } else {
                    None
                };
                tens.zip(ones).map(|(t, o)| t * 10 + o)
            } else if n.chars().count() == 1 {
                n.chars().next().and_then(digit)
            } else {
                None
            };
            parsed.map_or_else(|| c[0].to_owned(), |n| format!("第{n}"))
        })
        .into_owned()
}
fn blocks(body: &str, summary: &str) -> Vec<(String, String)> {
    let head = rx("【([^】]+)】");
    let all = head.captures_iter(summary).flatten().collect::<Vec<_>>();
    if all.len() > 1 && summary[..all[0].get(0).unwrap().start()].trim().is_empty() {
        if let Some((main, extra)) = body.split_once("【老师补充】") {
            let mut materials = blocks(main, summary);
            let switches: Vec<_> = rx(r"(?m)^\s*(阅读|完形|语法填空|七选五)(?=第\s*\d)")
                .captures_iter(extra)
                .flatten()
                .collect();
            if materials.len() == all.len()
                && let Some(first) = switches.first()
                && !yes(
                    r"\d|(?<![A-Za-z])[A-G](?![A-Za-z])",
                    &extra[..first.get(0).unwrap().start()],
                )
                && !extra.contains("【老师补充】")
            {
                for (i, switch) in switches.iter().enumerate() {
                    let mut owners = all
                        .iter()
                        .enumerate()
                        .filter(|(_, h)| h[1].contains(&switch[1]));
                    let Some((owner, _)) = owners.next().filter(|_| owners.next().is_none()) else {
                        break;
                    };
                    let end = switches
                        .get(i + 1)
                        .map_or(extra.len(), |s| s.get(0).unwrap().start());
                    materials[owner].0.push('\n');
                    materials[owner]
                        .0
                        .push_str(&extra[switch.get(0).unwrap().start()..end]);
                    if i + 1 == switches.len() {
                        return materials;
                    }
                }
            }
            return vec![(body.into(), head.replace_all(summary, "").into_owned())];
        }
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
            if offsets.is_empty() {
                // A transition can quote the title without its parenthesized
                // subtitle, or use the unique translated title in the header.
                let titles: Vec<_> = name
                    .split(['（', '）', '(', ')', '/', '／', '…', '·'])
                    .map(|s| s.trim().trim_end_matches('.').trim())
                    .filter(|s| {
                        s.chars().count() >= 4
                            && all.iter().filter(|h| h[1].contains(s)).count() == 1
                    })
                    .collect();
                offsets =
                    rx(r"(?m)^(?:接下来|接着|下面|现在|然后)(?:来)?(?:看|讲)[^。！？\n]{1,100}")
                        .find_iter(rest)
                        .flatten()
                        .filter(|m| titles.iter().any(|t| m.as_str().contains(t)))
                        .map(|m| m.start())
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

// A repeated, verbatim English option identifies the units inside it as
// quantities. Keep ordinary numbered fills available to the shared parser.
fn mask_quoted_quantities<'a>(body: &str, summary: &'a str) -> std::borrow::Cow<'a, str> {
    if !yes(
        r"\d+\s+(?:minutes?|hours?|days?|weeks?|months?|years?)\b",
        summary,
    ) {
        return std::borrow::Cow::Borrowed(summary);
    }
    let quote = rx(r"(?<!\d)\d{1,3}\s+([A-G]\s+[A-Za-z][A-Za-z0-9 ,'-]*)");
    let quantity = rx(r"\b\d+(?=\s+(?:minutes?|hours?|days?|weeks?|months?|years?)\b)");
    quote.replace_all(summary, |c: &fancy_regex::Captures<'_>| {
        if body.contains(c[1].trim_end_matches([' ', ','])) {
            quantity.replace_all(&c[0], "").into_owned()
        } else {
            c[0].to_owned()
        }
    })
}

// AA-115: in "第3句，第一空…第二空…" the blank numbers restart in each sentence.
// Keep the comma-separated pair on its own summary line, outside the shared item parser.
fn sentence_fills(body: &str, subtotal: &str) -> HashMap<String, [(String, bool); 2]> {
    let mut checked = HashMap::new();
    if !yes(r"第[ \t]*\d{1,3}[ \t]*句", body)
        || !yes(r"第[ \t]*[一二12][ \t]*空", body)
        || !yes(r"[A-Za-z][ \t]*[,，][ \t]*[A-Za-z]", subtotal)
            && !yes(r"第[ \t]*\d{1,3}[ \t]*句[，,：: \t]*第[一1]空", body)
    {
        return checked;
    }
    let body = numbered_ordinals(body);
    let headers = rx(r"第[ \t]*(\d{1,3})[ \t]*([句题])")
        .captures_iter(&body)
        .flatten()
        .collect::<Vec<_>>();
    let keys = HashSet::from(["1".to_owned(), "2".to_owned()]);
    let row = rx(
        r"(?m)^[ \t]*(\d{1,3})[ \t]+([A-Za-z][A-Za-z'’ \t-]*)(?:[,，][ \t]*([A-Za-z][A-Za-z'’ \t-]*)?)?[。.]?\r?$",
    );
    // A gloss ("提示词是 …") or the prefix of a longer verb phrase is not a fill.
    let fill = rx(
        r"(?:填(?:入|的是)?|答案(?:应为|是|为)|应该?用)[ \t]*[：:]?[ \t]*([A-Za-z][A-Za-z'’ \t-]*)",
    );
    for m in row.captures_iter(subtotal).flatten() {
        let mut owners = headers
            .iter()
            .enumerate()
            .filter(|(_, h)| &h[2] == "句" && h[1] == m[1]);
        let mut blanks = HashMap::new();
        if let Some((i, header)) = owners.next()
            && owners.next().is_none()
        {
            let end = headers
                .get(i + 1)
                .map_or(body.len(), |h| h.get(0).unwrap().start());
            let sentence = &body[header.get(0).unwrap().end()..end];
            blanks = sections_for(sentence, &keys, Some(&summary_evidence(sentence)));
            // Ordinary question references such as "2 填…" are not a second blank.
            blanks.retain(|key, _| yes(&format!(r"第[ \t]*{key}[ \t]*空"), sentence));
        }
        if !m[0].contains([',', '，']) && blanks.len() != 2 {
            continue;
        }
        let check = |key: &str, index| {
            let word = m.get(index).map_or("", |v| v.as_str().trim());
            let ok = blanks.get(key).is_some_and(|parts| {
                let [part] = parts.as_slice() else {
                    return false;
                };
                let mut answers = fill
                    .captures_iter(part)
                    .flatten()
                    .filter(|c| {
                        let span = c.get(0).unwrap();
                        summary_affirmed(part, span.start(), span.end())
                    })
                    .peekable();
                answers.peek().is_some() && answers.all(|c| c[1].trim().eq_ignore_ascii_case(word))
            });
            (word.to_owned(), ok)
        };
        checked.insert(m[1].to_owned(), [check("1", 2), check("2", 3)]);
    }
    checked
}

pub fn check_summary(body: &str, summary: &str, writing: bool) -> String {
    check_concluded(body, summary, writing, &[])
}
/// Compare the summary with the conclusion marked after each question. Only a
/// question without a usable mark is judged from the wording (AA-184).
pub fn check_concluded(
    body: &str,
    summary: &str,
    writing: bool,
    marks: &[Conclusion],
) -> String {
    let marks: Vec<_> = marks.iter().filter(|m| m.still_in(body)).collect();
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
        let items = crate::segments::summary_items(
            &mask_quoted_quantities(&exp, &subtotal),
            true,
            false,
            true,
        )
        .unwrap_or_default();
        // "第3题第一空" names a blank within question 3.
        let nested =
            rx(r"(第\s*\d+\s*题)\s*第[一二三四五六七八九十]+空").replace_all(&exp, "${1}的空");
        let numbered = numbered_ordinals(&nested);
        // An entire declarative sentence can be just a question/choice pair.
        let numbered = rx(r"(?m)(?:^|(?<=[。；;]))[ \t]*(?:第\s*)?(\d{1,3})\s*(?:题|空)?[ \t]+([A-G])(?=[ \t]*(?:[。；;]|$))")
            .replace_all(&numbered, "第${1}题选${2}");
        let pairs=rx(r"(?<![A-Za-z])([A-G])\s*归\s*(?:第\s*)?(\d{1,3})(?!\d)(?:\s*题)?(?=\s*[，,。；;！？?!\n]|\s*$)").replace_all(&numbered,"第${2}题选${1}");
        let pairs = rx(r"这(?:一)?题落在\s*([A-G])(?![A-Za-z])").replace_all(&pairs, "选${1}");
        let evidence = summary_evidence(&pairs);
        let sections = sections_for(
            &pairs,
            &items.iter().map(|(n, _, _)| n.clone()).collect(),
            Some(&evidence),
        );
        if items.is_empty()
            && let Some(w) = unnumbered_blank(&subtotal)
        {
            // A single blank printed without a number (AA-046): check the fill word against the
            // whole explanation of this block, with the same rules as a numbered blank.
            count += 1;
            let whole = [evidence.into_owned()];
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
        let fills = sentence_fills(&exp, &subtotal);
        for (n, l, w) in &items {
            count += 1;
            let unique = items.iter().filter(|(p, _, _)| p == n).count() == 1;
            if unique
                && l.is_empty()
                && let Some(pair) = fills.get(n)
            {
                for (i, (word, ok)) in pair.iter().enumerate() {
                    if !ok {
                        problems.push(format!("第{n}题第{}空 {word}", i + 1).trim_end().to_owned());
                    }
                }
                done.push(format!("{n} {}, {}", pair[0].0, pair[1].0));
                continue;
            }
            let parts = if unique {
                sections.get(n).map(Vec::as_slice).unwrap_or(&[])
            } else {
                &[]
            };
            if w == "待定" {
                pending.push(n.clone());
                continue;
            }
            if unique
                && let Some(mark) = marks
                    .iter()
                    .rev()
                    .find(|m| m.number == *n && m.still_in(&exp))
            {
                let same = if l.is_empty() {
                    // "2=had been moved, had been sealed" closes two blanks of one
                    // sentence; the summary may list them one by one.
                    std::iter::once(mark.answer.as_str())
                        .chain(mark.answer.split([',', '，', '、', ';', '；']))
                        .any(|a| crate::answer_flow::keys::answer_fits(w, a.trim(), true))
                } else {
                    mark.answer.starts_with(l.as_str())
                        && !mark.answer[l.len()..].starts_with(|c: char| c.is_ascii_alphabetic())
                };
                // The mark must also agree with a plain "选 X" or "X最合适" in
                // its own part.
                let part = [mark.section.clone()];
                let written = ["PICK", "ACCEPTED"]
                    .iter()
                    .filter(|_| !l.is_empty())
                    .map(|k| conclusions_for(&part, &[k], Some(n)))
                    .find(|v| !v.is_empty())
                    .unwrap_or_default();
                if !same {
                    problems.push(format!("第{n}题讲成 {}，汇总是 {}", mark.answer, format!("{l} {w}").trim()));
                } else if !written.is_empty() && !written.contains(l) {
                    problems.push(format!("第{n}题正文选{}，汇总选{l}", written.join("、")));
                } else {
                    done.push(if l.is_empty() { format!("{n} {w}") } else { format!("{n}{l}") });
                }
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
            if !l.is_empty() {
                explicit.extend(summary_choices(parts));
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

#[cfg(test)]
mod conclusion_tests {
    use super::*;
    use crate::brain::conclusions::take;

    fn note(reply: &str, summary: &str) -> String {
        let (body, marks) = take(reply);
        check_concluded(&body, summary, false, &marks)
    }

    #[test]
    fn fs_verify_035_marks_settle_wordings_the_text_rules_cannot_read() {
        let reply = "43这里看空后的 angry looks，感受是尴尬，选D embarrassed。frightened是害怕，confused是困惑，都不符合。〔43=D〕\n\n最后做29的词义题，A的Encouraged最贴。B的Forced程度过了，D的Allowed又太轻。〔29=A〕\n\n第5句第一空 leave 发生在前，用完成式，不用 to leave。〔56=to have left〕";
        let summary = "43 D embarrassed，29 A Encouraged，56 to have left";
        let (body, _) = take(reply);
        assert!(check_summary(&body, summary, false).contains("没有对应结论"));
        assert_eq!(note(reply, summary), "讲解与汇总相符：43D，29A，56 to have left");
        // One mark can close both blanks of a sentence.
        let two = "第2句两空都看过去时间点，动作先完成，又是被动，用过去完成时的被动。〔2=had been moved, had been sealed〕";
        assert!(note(two, "2 had been moved").starts_with("讲解与汇总相符"));
        assert!(note(two, "2 was moved").contains("汇总是 was moved"));
    }

    #[test]
    fn fs_verify_035_marks_still_expose_a_real_mismatch() {
        let reply = "第12题回到第二段，末句说的是结果，所以选 C。〔12=C〕\n\n第13题看转折后的句子，所以选 B。〔13=D〕";
        let found = note(reply, "12 A early，13 D late");
        assert!(found.contains("第12题讲成 C，汇总是 A early"), "{found}");
        assert!(found.contains("第13题正文选B，汇总选D"), "{found}");
        let accepted = "第14题比较四个选项，B最合适，其余都说过头。〔14=D〕";
        assert!(note(accepted, "14 D late").contains("第14题正文选B，汇总选D"));
        // Without marks the wording rules decide as before.
        assert_eq!(
            check_concluded("第12题选 C。", "12 A early", false, &[]),
            check_summary("第12题选 C。", "12 A early", false)
        );
    }

    #[test]
    fn fs_verify_035_a_mark_from_a_replaced_draft_is_ignored() {
        let (_, marks) = take("第12题看第二段的转折词，所以选 A。〔12=A〕");
        let body = "第12题回到第三段，末句说的是结果，所以选 C。";
        assert_eq!(check_concluded(body, "12 C late", false, &marks), "讲解与汇总相符：12C");
    }
}
