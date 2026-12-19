//! Normalize model-proposed tasks and bind explicit student numbers to printed sections.
#[cfg(feature = "native-ocr")]
pub mod classifier;
pub mod gap;
#[cfg(feature = "native-ocr")]
mod photo_pointer;
#[cfg(feature = "native-ocr")]
pub(crate) use photo_pointer::requests;
pub mod quoted;
use crate::{config::truthy, intake_text::question_numbers};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    sync::LazyLock,
};

static WRITING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("续写|应用文|作文|书面表达|写作|素材|语料|范文|描写|开头段|结尾段|好词好句").unwrap()
});
static CONTINUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("续写|语料|描写|情节|情感").unwrap());
static APPLICATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"应用文|书信|邮件|通知|邀请信|感谢信|建议信|道歉信|申请信|倡议|演讲稿|Dear\b")
        .unwrap()
});
static POINTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"第?\s*\d{1,3}\s*(?:题|空|小题)|这(?:道|个)?(?:题|空)|这篇|这一空|上面(?:那|这)")
        .unwrap()
});
/// Course methods for reading, seven-choice and cloze that a student may ask about without
/// naming the question type. Idioms such as 瞻前顾后 are left to the planner: a student may
/// be asking how to say them.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    let names = concat!(
        "三一致|褒贬一致|主客一致|同源替换|三化法|总起句做题法|对应词法|逻辑关系法",
        "|并列删除|因果选果|例子非答案|过度推测|比较级谨慎选|逻辑简化|题干永远对|题文同序",
        "|名词定出处|动词定逻辑|跳读定位|角色渗透|同根复现|大词原则|大小原则",
        "|首尾呼应法|核心名词法|重复定主旨|褒贬定态度|积极阅读法",
    );
    Regex::new(&format!("{names}|{DESCRIBED}")).unwrap()
});
/// Reading methods as students put them when they do not use the name (ticket 537 asked about
/// "并列项直接排除"). Only an adverb may stand between the two halves of a name.
const DESCRIBED: &str = concat!(
    "并列(?:项|选项|的选项|成分|内容|部分)?(?:就|都|要|可以|直接|一律|先)*(?:删除|排除|删掉|删去|去掉)",
    "|例子(?:就|都|一般|肯定)*(?:不是|非)答案|因果(?:关系)?(?:就|都|要)*选(?:结)?果",
    "|过度推断|比较级(?:就|都|要|一般)*谨慎",
);
/// Which way a logic word leans, as taught for seven-choice ("instead 前面一般跟贬义"). The
/// 前 or 后 of 以前, 之后, 最后 and the like says when, not where.
static LEAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        "(?:^|[^以之然最目先背此])[前后][面边]?",
        "(?:一般|通常|往往|必须|应该|只能|是否|是不是|都|要|常)*",
        r"(?:跟|接|搭配|用|是)[^，。；？?！!\n]{0,6}[褒贬]义",
    ))
    .unwrap()
});
/// Explicit passage letters outweigh shared headers or repeated OCR text.
fn passage_labels_differ(a: &str, b: &str) -> bool {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:阅读(?:理解)?|语法填空|passage|text|section)?\s*[\[【(（]?\s*([a-g])(?:\s*(?:篇|文|阅读|[.．、:：\]】)）]|$))").unwrap()
    });
    let label = |s: &str| LABEL.captures(s).map(|m| m[1].to_ascii_lowercase());
    matches!((label(a), label(b)), (Some(left), Some(right)) if left != right)
}
/// A generic description is not evidence of a different section.
pub(crate) fn different_section(a: &str, b: &str) -> bool {
    let title = |v: &str| {
        let v = v.trim();
        v.len() >= 3
            && v.bytes().all(|c| c.is_ascii_alphabetic())
            && !matches!(
                v.to_ascii_lowercase().as_str(),
                "grammar" | "reading" | "text" | "passage" | "part" | "section"
            )
    };
    passage_labels_differ(a, b) || title(a) && title(b) && !a.trim().eq_ignore_ascii_case(b.trim())
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn named(text: &str) -> Result<BTreeSet<u32>, String> {
    question_numbers(text).map_err(|e| e.to_string())
}
fn targets(numbers: &BTreeSet<u32>) -> String {
    numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
fn trim_to(text: &str, n: usize) -> &str {
    text.char_indices()
        .nth(n)
        .map_or(text, |(end, _)| &text[..end])
}
fn field(value: &Value, default: &str) -> String {
    if truthy(value) {
        crate::config::spelling(value)
    } else {
        default.to_owned()
    }
}
pub fn is_writing(kind: &str) -> bool {
    matches!(kind, "读后续写" | "应用文" | "作文其他")
}
pub fn is_objective(kind: &str) -> bool {
    matches!(kind, "阅读理解" | "七选五" | "完形填空" | "语法填空")
}
pub fn known_type(kind: &str) -> bool {
    is_writing(kind) || is_objective(kind) || matches!(kind, "客观题方法" | "听力" | "其他英语问题")
}
pub fn route<'a>(kind: &'a str, material: &str, writing: Option<bool>) -> &'a str {
    let kind = if kind == "方法问答" {
        "客观题方法"
    } else if known_type(kind) {
        kind
    } else {
        "其他英语问题"
    };
    if writing != Some(false) && WRITING.is_match(material) && !is_writing(kind) {
        return if CONTINUATION.is_match(material) {
            "读后续写"
        } else if APPLICATION.is_match(material) {
            "应用文"
        } else {
            "作文其他"
        };
    }
    if material.contains("语法填空") && matches!(kind, "客观题方法" | "其他英语问题")
    {
        return "语法填空";
    }
    // A question that points at one item ("这个空", "第16题", "这道听力题") keeps its type.
    let pointed = POINTS.is_match(material) || material.contains("听力题");
    // Ticket 523: asked as a vocabulary question, the course's rule of thumb was answered
    // from general usage and the reply contradicted the lecture.
    if kind == "其他英语问题" && !pointed && (NAMED.is_match(material) || LEAN.is_match(material))
    {
        return "客观题方法";
    }
    // Ticket 533: a reading method heard in a listening lesson was planned as listening, whose
    // material defines no method, and the reply could not say what the method was.
    if kind == "听力" && !pointed && NAMED.is_match(material) {
        return "客观题方法";
    }
    kind
}
pub fn clean_tasks(
    value: &Value,
    kind: &str,
    fallback_targets: &str,
    writing: Option<bool>,
) -> Vec<Value> {
    let mut result = Vec::new();
    let mixed = items(value).iter().any(|t| is_writing(s(&t["type"])));
    for t in items(value).iter().filter(|t| t.is_object()) {
        let mut seen = HashSet::new();
        let mut images = Vec::new();
        for v in items(&t["images"]) {
            if let Some(n) = v.as_u64().or_else(|| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                    .and_then(|s| s.parse().ok())
            }) && seen.insert(n)
            {
                images.push(n);
            }
        }
        let focus_text = field(&t["focus"], "");
        let focus = trim_to(&focus_text, 300);
        let declared = field(&t["type"], kind);
        let kind = if mixed && is_objective(&declared) {
            &declared
        } else {
            route(&declared, focus, writing)
        };
        let mut task = json!({"type":kind,"material":trim_to(&field(&t["material"],""),200),"targets":trim_to(&field(&t["targets"],"全部"),200),"images":images,"focus":focus});
        if matches!(kind, "阅读理解" | "客观题方法")
            && matches!(
                s(&t["reading_genre"]),
                "记叙文" | "说明文" | "议论文" | "应用文"
            )
        {
            task["reading_genre"] = t["reading_genre"].clone();
        }
        if is_writing(kind) {
            task["writing_sources"] = if truthy(&t["writing_sources"]) {
                t["writing_sources"].clone()
            } else {
                json!([])
            };
        }
        result.push(task);
    }
    if result.is_empty() {
        result.push(json!({"type":kind,"targets":fallback_targets,"images":[],"focus":""}));
    }
    result
}
pub fn paper_section(n: u32) -> Option<&'static str> {
    match n {
        21..=35 => Some("阅读理解"),
        36..=40 => Some("七选五"),
        41..=55 => Some("完形填空"),
        61..=70 => Some("语法填空"),
        _ => None,
    }
}
pub fn drop_numbers(tasks: &[Value], removed: &BTreeSet<u32>) -> Result<Vec<Value>, String> {
    if removed.is_empty() {
        return Ok(tasks.to_vec());
    }
    let mut result = Vec::new();
    for task in tasks {
        let mut nums = named(s(&task["targets"]))?;
        let mut kept = task.clone();
        if !nums.is_disjoint(removed) {
            nums.retain(|n| !removed.contains(n));
            if nums.is_empty() {
                continue;
            }
            kept["targets"] = targets(&nums).into();
        }
        result.push(kept);
    }
    Ok(if result.is_empty() {
        tasks.to_vec()
    } else {
        result
    })
}
pub fn ensure_numbers(
    tasks: &mut Vec<Value>,
    owed: &BTreeSet<u32>,
    kind: &str,
    current_images: &[i64],
) -> Result<(), String> {
    let mut missing = owed.clone();
    let mut home = None;
    let target_kind = if known_type(kind) {
        kind.to_owned()
    } else {
        tasks
            .first()
            .map_or("其他英语问题", |t| s(&t["type"]))
            .to_owned()
    };
    for (i, t) in tasks.iter().enumerate() {
        let nums = named(s(&t["targets"]))?;
        missing.retain(|n| !nums.contains(n));
        if home.is_none() && t["type"] == target_kind && !nums.is_empty() {
            home = Some(i);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let i=home.unwrap_or_else(||{tasks.push(json!({"type":target_kind,"material":"","targets":"","images":current_images,"focus":"学生补发的清晰照片"}));tasks.len()-1});
    missing.extend(named(s(&tasks[i]["targets"]))?);
    tasks[i]["targets"] = targets(&missing).into();
    Ok(())
}
pub fn place_numbers(
    tasks: &[Value],
    wanted: &BTreeSet<u32>,
    images: &[i64],
) -> Result<Vec<Value>, String> {
    let mut planned: Vec<_> = tasks
        .iter()
        .map(|t| named(s(&t["targets"])))
        .collect::<Result<_, _>>()?;
    let kinds: HashSet<_> = tasks
        .iter()
        .map(|t| s(&t["type"]))
        .filter(|k| is_objective(k))
        .collect();
    let low = planned.iter().flat_map(|s| s.iter()).chain(wanted).min();
    if kinds.len() < 2 || low.is_none_or(|n| *n <= 20) {
        return Ok(tasks.to_vec());
    }
    let mut stray = BTreeSet::new();
    let mut out = vec![];
    for (t, ns) in tasks.iter().zip(&mut planned) {
        let k = s(&t["type"]);
        let original = ns.len();
        // Papers without listening number their cloze 21 to 35. Where the student named no
        // number, a task planned from its page is what the planner read there.
        let read = wanted.is_empty() && !(s(&t["material"]).is_empty() && s(&t["focus"]).is_empty());
        if is_objective(k) && !read {
            ns.retain(|n| {
                if paper_section(*n).is_some_and(|section| section != k) {
                    stray.insert(*n);
                    false
                } else {
                    true
                }
            });
        }
        if original == ns.len() {
            out.push(t.clone());
        } else if !ns.is_empty() {
            let mut t = t.clone();
            t["targets"] = targets(ns).into();
            out.push(t);
        }
    }
    let whole: HashSet<_> = tasks
        .iter()
        .zip(&planned)
        .filter(|(_, ns)| ns.is_empty())
        .map(|(t, _)| s(&t["type"]))
        .collect();
    stray.extend(wanted.iter().filter(|n| {
        !planned.iter().any(|set| set.contains(n))
            && paper_section(**n).is_some_and(|k| !whole.contains(k))
    }));
    for n in stray {
        let k = paper_section(n).expect("only assigned sections enter stray numbers");
        let mut home = None;
        for (i, t) in out.iter().enumerate() {
            if t["type"] == k && !named(s(&t["targets"]))?.is_empty() {
                home = Some(i);
                break;
            }
        }
        let i = home.unwrap_or_else(|| {
            out.push(json!({"type":k,"material":"","targets":"","images":images,"focus":""}));
            out.len() - 1
        });
        let mut nums = named(s(&out[i]["targets"]))?;
        nums.insert(n);
        out[i]["targets"] = targets(&nums).into();
    }
    Ok(out)
}
pub fn context_missing(q: &Value, flagged: bool) -> bool {
    let parts = items(&q["parts"]);
    let pictures = parts
        .iter()
        .chain(items(&q["history"]).iter().flat_map(|h| items(&h["parts"])))
        .any(|p| p["kind"] == "image");
    flagged
        || !pictures
            && POINTS.is_match(
                &parts
                    .iter()
                    .filter(|p| p["kind"] != "image")
                    .map(|p| s(&p["text"]))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
}
