//! Check the answer's cited option against this worksheet, its number, and its photographed bank.
use super::*;
use crate::{
    config::truthy,
    planning::quoted::review_kind,
    segments,
    service::question_review::summary::{affirmed, sections},
};
use std::collections::HashSet;
mod printed;
use printed::words;
type Choice = (String, String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue(pub String, pub String, pub String, pub &'static str);
impl Issue {
    fn new(c: &Choice, why: &'static str) -> Self {
        Self(c.0.clone(), c.1.clone(), c.2.clone(), why)
    }
    pub fn reason(&self) -> String {
        let Self(n, l, w, why) = self;
        let cause = match *why {
            "absent" => "照片文字缺少所引选项",
            "letter" => "原卷字母与选项文字不符",
            "other_question" => "引用了另一题的选项",
            "visual" => "与原图复读的同题选项不符",
            "unlocated" => "未能定位到本题的完整选项",
            "reused" => "同一篇七选五的两个空用了同一选项",
            "passage_text" => "把空旁的正文当作备选句",
            "gap_bank_unverified" => "引文紧邻正文空号，尚未读全本篇备选句",
            v => v,
        };
        format!("第{n}题 {l} {w}（{cause}）")
    }
}
fn put(out: &mut Vec<Issue>, issue: Issue, replace: bool) {
    if let Some(old) = out.iter_mut().find(|x| x.0 == issue.0) {
        if replace {
            *old = issue
        }
    } else {
        out.push(issue)
    }
}
fn complete(v: &Value, alphabet: &str) -> bool {
    v.as_object().is_some_and(|m| {
        m.len() == alphabet.len() && alphabet.chars().all(|c| m.contains_key(&c.to_string()))
    })
}
pub(super) fn contains(s: &str, q: &[String]) -> bool {
    !q.is_empty() && words(s).windows(q.len()).any(|w| w == q)
}
pub(super) fn other_row<'a>(bank: &'a Value, letter: &str, q: &[String]) -> Option<&'a str> {
    if !complete(bank, "ABCDEFG") || q.len() < 3 || contains(s(bank, letter), q) {
        return None;
    }
    let mut matches = bank
        .as_object()?
        .iter()
        .filter(|(_, v)| contains(v.as_str().unwrap_or_default(), q));
    let (label, _) = matches.next()?;
    matches.next().is_none().then_some(label.as_str())
}
fn read_matches(opts: &str, letter: &str, q: &[String]) -> Option<bool> {
    let pattern = rx(r"(?<![a-zA-Z])([A-G])\s*[.．、]\s*");
    let labels = pattern.captures_iter(opts).flatten().collect::<Vec<_>>();
    if q.is_empty() || labels.iter().map(|m| &m[1]).collect::<HashSet<_>>().len() != labels.len() {
        return None;
    }
    let i = labels.iter().position(|m| &m[1] == letter)?;
    let w = words(
        &opts[labels[i].get(0)?.end()
            ..labels
                .get(i + 1)
                .map_or(opts.len(), |v| v.get(0).unwrap().start())],
    );
    (!w.is_empty()).then(|| w.starts_with(q))
}
pub(super) fn asserts(part: &str, start: usize, end: usize) -> bool {
    let left = part[..start]
        .rsplit(['。', '！', '？', '；', '\n'])
        .next()
        .unwrap_or("");
    let right = part[end..]
        .split(['。', '！', '？', '；', '\n'])
        .next()
        .unwrap_or("")
        .chars()
        .take(90)
        .collect::<String>();
    !yes(
        r"(?:假设|假如|如果|若把|误以为|不要说|不能说)[^，,]{0,20}\z",
        left,
    ) && !yes(
        r"(?:这种|这样的|这个)(?:解读|理解|说法|解释)(?:是|并)?(?:不对|错误|有误|不成立|不正确)",
        &right,
    ) && affirmed(part, start, end)
}
pub(super) const ROW_QUOTE: &str = r#"(?<![A-Za-z])([A-G])(?![A-Za-z])(?:项|选项)?\s*(?:的(?:原句|原文)?|(?:的)?(?:原句|原文)是)?\s*[.：:“「"]?\s*([A-Za-z][A-Za-z’'“”" ,\-]*)"#;
pub(super) fn misquotes(body: &str, choices: &[Choice], items: &Value) -> Vec<Issue> {
    let keys = choices
        .iter()
        .map(|c| &c.0)
        .filter(|n| items.get(n).is_some())
        .cloned()
        .collect();
    let parts = sections(body, &keys);
    let pattern = rx(ROW_QUOTE);
    let mut out = vec![];
    for (n, _, _) in choices {
        let Some(parts) = parts.get(n) else { continue };
        let bank = &items[n]["options"];
        if !complete(bank, "ABCDEFG") {
            continue;
        }
        let Some((_, selected, _)) = choices.iter().rev().find(|c| &c.0 == n) else {
            continue;
        };
        for part in parts {
            for c in pattern.captures_iter(part).flatten() {
                let m = c.get(0).unwrap();
                if &c[1] != selected || !asserts(part, m.start(), m.end()) {
                    continue;
                }
                let cited = words(&c[2]);
                let print = s(bank, selected);
                let row = words(print);
                let changed = cited.len() >= 7
                    && row.len() >= 7
                    && row[0] != cited[0]
                    && row[row.len() - 5..] == cited[cited.len() - 5..]
                    && !contains(print, &cited);
                if changed || other_row(bank, selected, &cited).is_some() {
                    put(
                        &mut out,
                        Issue(n.clone(), selected.clone(), c[2].trim().into(), "visual"),
                        true,
                    );
                }
            }
        }
    }
    out
}
fn numbered_worksheet(t: &Value, pages: &[String]) -> bool {
    t["type"] == "其他英语问题"
        && rx(r"(?<![A-Za-z])([A-D])\s*[.．、]")
            .captures_iter(&pages.join("\n"))
            .flatten()
            .map(|c| c[1].to_string())
            .collect::<HashSet<_>>()
            .len()
            >= 3
}
pub fn worksheet(q: &Value, t: &Value) -> bool {
    numbered_worksheet(t, &evidence::task_pages(q, t))
}
pub fn issues(q: &Value, t: &Value, summary: &str, body: &str) -> Result<Vec<Issue>> {
    let pages = evidence::task_pages(q, t);
    if summary.is_empty()
        || pages.is_empty() && !truthy(&t["_gap_print"]) && !truthy(&t["_semantic_items"])
    {
        return Ok(vec![]);
    }
    let choices = segments::summary_items(summary, true, false, false)?
        .into_iter()
        .filter(|c| !c.1.is_empty())
        .collect::<Vec<_>>();
    let plain = segments::summary_items(summary, false, false, false)?;
    let mut found = vec![];
    let kind = s(t, "type");
    for i in printed::page_quotes(&choices, &pages)
        .into_iter()
        .chain(printed::banks_and_passage(&plain, &pages, kind))
    {
        put(&mut found, i, true);
    }
    let worksheet = numbered_worksheet(t, &pages);
    let numbers = if worksheet {
        evidence::printed_rows(&pages)
            .into_iter()
            .map(|r| s(&r, "number").to_owned())
            .collect()
    } else {
        HashSet::new()
    };
    let wanted = choices.iter().map(|c| c.0.clone()).collect();
    let verified = cloze::photographed_options(q, t, &wanted);
    let reading = review_kind(t) == "阅读理解";
    let selected = set(&t["images"]);
    let photos = list(&q["image_catalog"])
        .iter()
        .filter(|p| {
            p["image_number"]
                .as_i64()
                .is_some_and(|n| selected.contains(&n))
        })
        .collect::<Vec<_>>();
    let sheet = if reading {
        evidence::reading_transcript(&photos, &wanted, false)
    } else {
        None
    };
    let material = pages.join("\n");
    for c in &choices {
        let (n, l, content) = c;
        let tokens = words(content);
        let mut visual = t["items"].get(n).filter(|v| truthy(v));
        let opts = verified
            .get(n)
            .filter(|v| truthy(v))
            .or_else(|| sheet.map(|v| &v["questions"][n]["options"]));
        let transcribed=opts.filter(|v|complete(v,"ABCD")).map(|map|serde_json::json!({"options":map.as_object().unwrap().iter().map(|(k,v)|format!("{k}. {}",v.as_str().unwrap_or(""))).collect::<Vec<_>>().join(" ")}));
        if let Some(v) = &transcribed {
            visual = Some(v)
        }
        let mut gap = None;
        if kind == "七选五" {
            let bank = &t["_gap_print"][n]["options"];
            if truthy(bank) {
                gap = bank
                    .get(l)
                    .filter(|_| !tokens.is_empty())
                    .map(|v| contains(v.as_str().unwrap_or(""), &tokens))
            } else {
                let located = &t["_semantic_items"][n]["options"];
                if complete(located, "ABCDEFG") && !tokens.is_empty() {
                    if contains(s(located, l), &tokens) {
                        gap = Some(true);
                    } else if other_row(located, l, &tokens).is_some() {
                        gap = Some(false);
                    }
                }
            }
        }
        match gap.or_else(|| visual.and_then(|v| read_matches(s(v, "options"), l, &tokens))) {
            Some(true) => found.retain(|i| &i.0 != n),
            Some(false) => put(&mut found, Issue::new(c, "visual"), true),
            None if worksheet && !content.is_empty() && !numbers.contains(n)
                || reading
                    && visual.is_none()
                    && kind == "客观题方法"
                    && t["_semantic_items"].get(n).is_none()
                    && yes(
                        &format!(r"(?<!\d){}\s*[.．、)]", regex::escape(n)),
                        &material,
                    ) =>
            {
                put(&mut found, Issue::new(c, "unlocated"), false)
            }
            None => {}
        }
    }
    if kind == "七选五" && choices.len() <= 5 && wanted.len() == choices.len() {
        for i in misquotes(body, &choices, &t["_semantic_items"]) {
            put(&mut found, i, true)
        }
        for c in &choices {
            if choices.iter().any(|x| x.0 != c.0 && x.1 == c.1) {
                put(&mut found, Issue::new(c, "reused"), true)
            }
        }
    }
    Ok(found)
}
#[cfg(all(windows, feature = "native-ocr"))]
pub fn check<T: crate::brain::Transport>(
    ctx: &Review,
    teacher: &mut crate::brain::model::Teacher<T>,
    q: &Value,
    t: &mut Value,
    summary: &str,
    body: &str,
) -> Result<Option<String>> {
    let selected = set(&t["images"]);
    let photos = list(&q["image_catalog"])
        .iter()
        .filter(|p| {
            p["image_number"]
                .as_i64()
                .is_some_and(|n| selected.contains(&n))
        })
        .cloned()
        .collect::<Vec<_>>();
    if photos.is_empty() || summary.is_empty() {
        return Ok(None);
    }
    let found = issues(q, t, summary, body)?;
    let gaps = evidence::missing_targets(s(t, "targets"), summary);
    if found.is_empty() && gaps.is_empty() {
        return Ok(None);
    }
    let mut said = found.iter().map(Issue::reason).collect::<Vec<_>>();
    if !gaps.is_empty() {
        said.push(format!("缺少指定题号 {}", gaps.join("、")));
    }
    let numbers = found
        .iter()
        .filter(|i| i.3 != "reused" && t["items"].get(&i.0).is_none())
        .map(|i| i.0.clone())
        .collect::<Vec<_>>();
    if teacher.figure_reader.is_some()
        && truthy(&ctx.cfg.values["u2_enabled"])
        && !numbers.is_empty()
    {
        ctx.activity(&format!(
            "U2-Flash 看图重读第 {} 题的题干和选项",
            numbers.join("、")
        ))?;
        match reread::items(teacher, &photos, &numbers, t, t["type"] == "七选五") {
            Ok(read) => reread::add_to(t, "items", &read),
            Err(e) => ctx.event(
                "WARN",
                &format!("选项核对：{}；原图复读失败（{e}）", said.join("；")),
            )?,
        }
    }
    let mut reasons = issues(q, t, summary, body)?
        .iter()
        .filter(|i| i.3 != "unlocated")
        .map(Issue::reason)
        .collect::<Vec<_>>();
    if !gaps.is_empty() {
        reasons.push(format!("汇总缺少指定题号 {}", gaps.join("、")));
    }
    if reasons.is_empty() {
        return Ok(None);
    }
    let why = reasons.join("；");
    ctx.event("WARN", &format!("选项核对：{why}，按本题题面重答"))?;
    t["paper_review"] = why.into();
    let again = teacher.answer(q, t, ctx.index, ctx.total)?;
    let (clean, _) = segments::split_unclear(&again);
    let (body, updated) = segments::split_summary(&clean);
    Ok((!body.is_empty()
        && !updated.is_empty()
        && evidence::missing_targets(s(t, "targets"), updated)
            .iter()
            .all(|n| gaps.contains(n)))
    .then_some(again))
}
