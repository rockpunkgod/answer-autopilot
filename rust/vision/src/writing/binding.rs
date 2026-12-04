use super::{KINDS, shared_sections};
use crate::checked_papers::{remove, rows, text, truthy};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};
static PREVIOUS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("上次|刚才|前面那|之前那|接着|这篇再").unwrap());
static PROMPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("阅读下面|假[定设]你|按.{0,4}要求|续写.{0,5}段落").unwrap());
static DEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bDear\b").unwrap());
static SIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:yours|sincerely|best regards)\b").unwrap());
static ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:只(?:想|需要)?(?:看|改|批|讲|要)?|仅(?:看|改)?)\s*(应用文|(?:读后)?续写)")
        .unwrap()
});
static FIRST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"先(?:看|改|批|讲)?\s*(应用文|(?:读后)?续写)").unwrap());
static GUIDANCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"帮(?:我(?:们)?|忙)?\s*(?:一起|试着|来|去)?\s*(?:续)?写|思路|范文|指导|构思|素材|示范|",
        r"(?:怎么|怎样|如何)\s*(?:来|去|才能?)?\s*(?:写|设计|安排|设置|展开|推进|衔接|过渡|收尾)|",
        r"(?:设计|安排|推进|衔接|过渡)\s*的?\s*(?:原则|标准|要点)\s*(?:是什么|有哪些|有什么)|",
        r"(?:设计|安排|推进|衔接|过渡)\s*(?:有哪些|有什么|有何)\s*(?:原则|标准|要点)|",
        r"(?:能不能|可不可以|是不是可以|能否)[^。？！?!]{0,28}(?:当作|当做|作为)[^。？！?!]{0,8}",
        r"(?:情节|转折|波折|冲突|结尾|解决办法|解决方法)|",
        r"(?:当作|当做|作为)[^。？！?!]{0,8}(?:情节|转折|波折|冲突|结尾|解决办法|解决方法)",
        r"\s*(?:可以|合适|行)(?:吗|么)"
    ))
    .unwrap()
});
fn english(s: &str) -> Vec<String> {
    super::ENGLISH
        .find_iter(&s.to_lowercase())
        .map(|m| m.as_str().to_owned())
        .collect()
}
static VERSIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("分别|各自|各批|两[份篇版]|[两二2]篇|初稿|原稿|范文|範文|参考|对比|对照|第一张|第二张|图[一二12]").unwrap()
});
static NOTES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("草稿|提纲|构思|关键词|初稿|分别|各自|对比|对照|第[一二三四1-4]张|图[一二三四1-4]")
        .unwrap()
});
static REGION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?:手写|零散|散列)关键词|构思笔记|写作提纲").unwrap());
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[（(](?:关键词草稿|构思笔记|写作提纲)[）)]$").unwrap());
fn longest(a: &[String], b: &[String]) -> (usize, usize) {
    let mut prev = vec![0; b.len() + 1];
    let mut best = (0, 0);
    for word in a {
        let mut next = vec![0; b.len() + 1];
        for (j, v) in b.iter().enumerate() {
            if word == v {
                let len = prev[j] + 1;
                next[j + 1] = len;
                if len > best.1 {
                    best = (j + 1 - len, len)
                }
            }
        }
        prev = next
    }
    best
}
fn completed(prompt: &str, draft: &str, short: &Value) -> Option<Value> {
    let lines: Vec<_> = prompt
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() < 2 {
        return None;
    }
    let second = english(lines.last()?);
    let end = english(text(&short["last"]));
    let above = english(&lines[..lines.len() - 1].join(" "));
    let written = english(draft);
    if second.len() < 7
        || end.len() < 3
        || above.len() < 3
        || above[above.len() - 3..] != end[end.len() - 3..]
    {
        return None;
    }
    let mut matches = Vec::new();
    for i in 0..written.len() {
        if written.get(i..i + 3) != Some(&second[..3]) {
            continue;
        }
        for len in [second.len(), second.len() - 1, second.len() + 1] {
            let span = &written[i..(i + len).min(written.len())];
            if span.len() < 3 || span[span.len() - 3..] != second[second.len() - 3..] {
                continue;
            }
            let (a, b) = if span.len() >= second.len() {
                (span, second.as_slice())
            } else {
                (second.as_slice(), span)
            };
            if a == b
                || (a.len() == b.len() + 1
                    && (3..a.len() - 3).any(|j| a[..j] == b[..j] && a[j + 1..] == b[j..]))
            {
                matches.push((i, i + len))
            }
        }
    }
    let &[(before, after)] = matches.as_slice() else {
        return None;
    };
    let (start, len) = longest(&above, &written[..written.len().min(18)]);
    if len < 7 || start >= 7 || before < start + len + 7 || written.len() < after + 7 {
        return None;
    }
    Some(
        json!({"first":written[start..start+len].join(" "),"second":lines.last()?,"after_second":written[after..after+7].join(" ")}),
    )
}
pub fn continuation_versions(units: &[Value], photos: &[Value], words: &str) -> Vec<Value> {
    if VERSIONS.is_match(words) {
        return units.to_vec();
    }
    let read = |n: &Value| {
        photos
            .iter()
            .find(|p| &p["image_number"] == n)
            .map(|p| text(&p["text"]))
            .unwrap_or("")
    };
    let mut out = units.to_vec();
    let mut removed = HashSet::new();
    for (i, u) in units.iter().enumerate() {
        let candidate = |u: &Value| {
            u["kind"] == "读后续写"
                && u["status"] == "pending"
                && !truthy(&u["paired_from"])
                && rows(&u["prompt"]).len() == 1
                && rows(&u["draft"]).len() == 1
        };
        if !candidate(u) || u["draft"][0][0] != u["prompt"][0][0] {
            continue;
        }
        let pair: Vec<_> = units
            .iter()
            .enumerate()
            .filter(|(_, v)| candidate(v) && v["prompt"][0] == u["prompt"][0])
            .collect();
        if pair.len() != 2 {
            continue;
        }
        let Some(&(j, full)) = pair
            .iter()
            .find(|(_, v)| v["draft"][0][0] != u["prompt"][0][0])
        else {
            continue;
        };
        if let Some(anchors) = completed(read(&u["prompt"][0][0]), read(&full["draft"][0][0]), u) {
            out[j]["paragraph_evidence"] = anchors;
            out[j]["prompt_excerpt"] = u["draft"].clone();
            out[j]["source_excerpt"] = u.get("source_draft").cloned().unwrap_or_else(|| json!([]));
            removed.insert(i);
        }
    }
    out.into_iter()
        .enumerate()
        .filter(|(i, _)| !removed.contains(i))
        .map(|(_, v)| v)
        .collect()
}
pub fn attach_planning_notes(units: &[Value], photos: &[Value], words: &str) -> Vec<Value> {
    if NOTES.is_match(words) {
        return units.to_vec();
    }
    let article = |u: &Value| {
        u["kind"] == "应用文"
            && u["status"] == "pending"
            && !truthy(&u["paired_from"])
            && truthy(&u["draft"])
            && truthy(&u["prompt"])
    };
    let mut out = units.to_vec();
    let mut removed = HashSet::new();
    for (i, u) in units.iter().enumerate().filter(|(_, u)| {
        article(u) && rows(&u["draft"]).len() == 1 && rows(&u["prompt"]).len() == 1
    }) {
        let p = &u["draft"][0][0];
        let place = text(&u["draft"][0][1]);
        if p != &u["prompt"][0][0]
            || (!REGION.is_match(place) && !LABEL.is_match(text(&u["label"])))
        {
            continue;
        }
        let owners: Vec<_> = units
            .iter()
            .enumerate()
            .filter(|(_, full)| {
                if !article(full)
                    || !rows(&full["prompt"]).contains(&u["prompt"][0])
                    || rows(&full["draft"]).iter().any(|r| &r[0] == p)
                {
                    return false;
                }
                let title = english(text(&full["label"]));
                if title.len() < 2 {
                    return false;
                }
                let on_page = |n: &Value| {
                    photos.iter().any(|photo| {
                        &photo["image_number"] == n
                            && text(&photo["text"])
                                .lines()
                                .any(|line| english(line) == title)
                    })
                };
                on_page(p) && rows(&full["draft"]).iter().any(|r| on_page(&r[0]))
            })
            .map(|(j, _)| j)
            .collect();
        if let &[owner] = owners.as_slice() {
            if out[owner]["planning_notes"].is_null() {
                out[owner]["planning_notes"] = json!([])
            }
            out[owner]["planning_notes"]
                .as_array_mut()
                .unwrap()
                .push(place.into());
            removed.insert(i);
        }
    }
    out.into_iter()
        .enumerate()
        .filter(|(i, _)| !removed.contains(i))
        .map(|(_, v)| v)
        .collect()
}
pub fn separate_prompt_sheet(
    question: &Value,
    tasks: &mut [Value],
    words: &str,
    current_photos: &[Value],
) -> String {
    let units = rows(&question["context_plan"]["writing_units"]);
    let Some(task) = tasks
        .iter_mut()
        .find(|t| truthy(&t["unit"]["draft"]) && !truthy(&t["unit"]["prompt"]))
    else {
        return String::new();
    };
    if GUIDANCE.is_match(words) {
        return String::new();
    }
    let only = wanted(&ONLY, words);
    let mut pages = serde_json::Map::new();
    for u in units.iter().filter(|u| {
        truthy(&u["prompt"])
            && !truthy(&u["draft"])
            && matches!(text(&u["status"]), "仅题面" | "skipped_by_student")
            && only.is_none_or(|s| text(&u["kind"]).contains(s))
    }) {
        for r in rows(&u["prompt"]) {
            if current_photos.iter().any(|p| p["image_number"] == r[0]) {
                let entries = pages
                    .entry(r[0].to_string())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .unwrap();
                entries.push(json!([
                    if truthy(&u["label"]) {
                        &u["label"]
                    } else {
                        &u["kind"]
                    },
                    r[1]
                ]))
            }
        }
    }
    if pages.is_empty() {
        return String::new();
    }
    let mut clauses = Vec::new();
    for (i, p) in current_photos.iter().enumerate() {
        if let Some(regions) = pages.get(&p["image_number"].to_string()) {
            let titles = rows(regions)
                .iter()
                .map(|r| text(&r[0]))
                .collect::<Vec<_>>()
                .join("、");
            clauses.push(format!("这次发来的第{}张图里还有{titles}", i + 1));
        }
    }
    task["separate_prompt_regions"] = pages.into();
    format!(
        "{}。这些题面暂时没有配到对应的手稿，我按各篇手稿上实际写的内容给你改了。",
        clauses.join("；")
    )
}
fn resembles(raw: &str, prompt: &str, kind: &str) -> bool {
    let hand = english(raw);
    let printed = english(prompt);
    if hand.len() < 30 || PROMPT.is_match(raw) || printed.join(" ").contains(&hand.join(" ")) {
        return false;
    }
    match kind {
        "应用文" => DEAR.is_match(raw) && SIGN.is_match(raw),
        "读后续写" => hand.windows(4).any(|s| printed.windows(4).any(|p| p == s)),
        _ => false,
    }
}
fn genre_span(raw: &str, kind: &str) -> Option<(usize, usize)> {
    let [a, b] = shared_sections(raw)?;
    match kind {
        "应用文" => Some((a, b)),
        "读后续写" => Some((b, raw.len())),
        _ => None,
    }
}
fn add(bindings: &mut Vec<Value>, role: &str, id: i64, raw: &str, a: usize, b: usize) {
    let entry =
        json!({"role":role,"id":id,"span":[raw[..a].chars().count(),raw[..b].chars().count()]});
    if !bindings.contains(&entry) {
        bindings.push(entry)
    }
}
fn selected(s: &str, lo: usize, hi: usize) -> String {
    s.chars().skip(lo).take(hi.saturating_sub(lo)).collect()
}
pub fn bind_writing_tasks<Q>(
    question: &Value,
    tasks: &mut [Value],
    scope: &str,
    source_ids: &[i64],
    request_parts: Q,
) where
    Q: Fn(&Value) -> Vec<Value>,
{
    let remaining = tasks.len();
    let writing: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| KINDS.contains(&text(&t["type"])))
        .map(|(i, _)| i)
        .collect();
    if writing.is_empty() {
        return;
    }
    let mut excluded: HashSet<_> = tasks
        .iter()
        .filter_map(|t| t["quoted_rule"].as_i64())
        .collect();
    let roles = &question["reading"]["part_roles"];
    if roles
        .as_object()
        .is_some_and(|r| r.values().any(|v| v == "writing"))
        && remaining > writing.len()
    {
        for p in rows(&question["parts"]) {
            if let Some(id) = p["id"].as_i64()
                && truthy(&p["quoted"])
                && matches!(text(&roles[id.to_string()]), "general_rule" | "other")
            {
                excluded.insert(id);
            }
        }
    }
    let mut q = question.clone();
    if !excluded.is_empty()
        && let Some(parts) = q["parts"].as_array_mut()
    {
        parts.retain(|p| !p["id"].as_i64().is_some_and(|n| excluded.contains(&n)))
    }
    let parts = rows(&q["parts"]);
    let current = q["id"].as_i64();
    if current.is_none() || parts.iter().all(|p| p["id"].is_null()) {
        for i in writing {
            remove(&mut tasks[i], "writing_sources")
        }
        return;
    }
    let mut linked: BTreeSet<i64> = parts
        .iter()
        .filter_map(|p| p["quoted"]["question_id"].as_i64())
        .filter(|n| *n != 0)
        .collect();
    let requests = request_parts(&q);
    let request_ids: HashSet<_> = requests.iter().filter_map(|p| p["id"].as_i64()).collect();
    let words = requests
        .iter()
        .map(|p| text(p.get("student_text").unwrap_or(&p["text"])))
        .collect::<Vec<_>>()
        .join("\n");
    if linked.is_empty()
        && scope != "new"
        && (matches!(q["intent"]["category"].as_i64(), Some(2..=6)) || PREVIOUS.is_match(&words))
    {
        linked.extend(source_ids)
    }
    let mut available = HashMap::new();
    let mut order = Vec::new();
    for p in rows(&q["history"])
        .iter()
        .flat_map(|h| rows(&h["parts"]))
        .chain(parts)
        .chain(rows(&q["image_catalog"]))
    {
        if let Some(id) = p["id"].as_i64() {
            if available.insert(id, p).is_none() {
                order.push(id)
            }
        }
    }
    order.retain(|mid| {
        available[mid]["question_id"]
            .as_i64()
            .is_some_and(|n| Some(n) == current || linked.contains(&n))
    });
    available.retain(|k, _| order.contains(k));
    let pages: Vec<_> = order
        .iter()
        .copied()
        .filter(|id| shared_sections(text(&available[id]["text"])).is_some())
        .collect();
    for &idx in &writing {
        let task = &mut tasks[idx];
        if task.get("writing_history").is_some() {
            continue;
        }
        let kind = text(&task["type"]).to_owned();
        let numbers = rows(&task["images"]).to_vec();
        let mut bindings = Vec::new();
        for item in rows(&task["writing_sources"]) {
            let Some(mid) = item["id"].as_i64().filter(|k| available.contains_key(k)) else {
                continue;
            };
            let role = text(&item["role"]);
            if !matches!(role, "prompt" | "draft" | "request")
                || (role == "request"
                    && available[&mid]["role"] == "context"
                    && !request_ids.contains(&mid))
            {
                continue;
            }
            let raw = text(&available[&mid]["text"]);
            let (mut lo, mut hi) = (0, raw.len());
            let (start, end) = (text(&item["start"]), text(&item["end"]));
            if truthy(&item["start"]) || truthy(&item["end"]) {
                if start.is_empty()
                    || end.is_empty()
                    || raw.matches(start).count() != 1
                    || raw.matches(end).count() != 1
                {
                    continue;
                }
                let (a, b) = (raw.find(start).unwrap(), raw.rfind(end).unwrap());
                if b < a {
                    continue;
                }
                (lo, hi) = (a, b + end.len());
            }
            if role == "draft" && pages.contains(&mid) && (start.is_empty() || end.is_empty()) {
                continue;
            }
            if matches!(role, "prompt" | "draft")
                && let Some((a, b)) = genre_span(raw, &kind)
            {
                lo = lo.max(a);
                hi = hi.min(b)
            }
            if lo < hi && !raw[lo..hi].trim().is_empty() {
                add(&mut bindings, role, mid, raw, lo, hi)
            }
        }
        let conflicts: BTreeSet<_> = bindings
            .iter()
            .filter(|b| {
                b["role"] == "prompt"
                    && bindings.iter().any(|o| {
                        o["role"] == "draft"
                            && o["id"] == b["id"]
                            && o["span"][0].as_u64() < b["span"][1].as_u64()
                            && b["span"][0].as_u64() < o["span"][1].as_u64()
                    })
            })
            .filter_map(|b| b["id"].as_i64())
            .collect();
        bindings.retain(|b| !conflicts.contains(&b["id"].as_i64().unwrap()));
        for mid in &conflicts {
            let raw = text(&available[mid]["text"]);
            let (a, b) = genre_span(raw, &kind).unwrap_or((0, raw.len()));
            add(&mut bindings, "material", *mid, raw, a, b)
        }
        let mut related: Vec<_> = pages
            .iter()
            .copied()
            .filter(|mid| available[mid]["question_id"].as_i64() == current)
            .collect();
        if related.is_empty() {
            related.extend(pages.iter().copied().filter(|mid| {
                available[mid]["question_id"]
                    .as_i64()
                    .is_some_and(|n| linked.contains(&n))
            }))
        }
        if let [mid] = related.as_slice()
            && !conflicts.contains(mid)
            && !bindings.iter().any(|b| b["id"].as_i64() == Some(*mid))
        {
            let raw = text(&available[mid]["text"]);
            if let Some((a, b)) = genre_span(raw, &kind) {
                add(&mut bindings, "prompt", *mid, raw, a, b)
            }
        }
        let prompt = bindings
            .iter()
            .filter(|b| b["role"] == "prompt")
            .map(|b| {
                selected(
                    text(&available[&b["id"].as_i64().unwrap()]["text"]),
                    b["span"][0].as_u64().unwrap() as usize,
                    b["span"][1].as_u64().unwrap() as usize,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        for &mid in &order {
            let p = available[&mid];
            if !numbers.contains(&p["image_number"])
                || bindings.iter().any(|b| b["id"].as_i64() == Some(mid))
            {
                continue;
            }
            let raw = text(&p["text"]);
            let role = if !prompt.is_empty() && resembles(raw, &prompt, &kind) {
                "draft"
            } else {
                "material"
            };
            add(&mut bindings, role, mid, raw, 0, raw.len())
        }
        let images: BTreeSet<_> = bindings
            .iter()
            .filter_map(|b| available[&b["id"].as_i64()?]["image_number"].as_i64())
            .filter(|n| *n != 0)
            .collect();
        task["writing_sources"] = bindings.into();
        task["images"] = json!(images);
        task["writing_history"] = json!(linked);
    }
    let assigned: HashSet<_> = writing
        .iter()
        .flat_map(|&i| rows(&tasks[i]["writing_sources"]))
        .filter_map(|b| b["id"].as_i64())
        .collect();
    for i in writing {
        let task = &mut tasks[i];
        for p in parts {
            let Some(id) = p["id"].as_i64() else { continue };
            if p["kind"] == "text" && p["role"] == "context" && !request_ids.contains(&id) {
                continue;
            }
            if available.contains_key(&id)
                && !assigned.contains(&id)
                && (p["kind"] == "text" || remaining == 1)
            {
                let raw = text(&p["text"]);
                let source = json!({"role":"material","id":id,"span":[0,raw.chars().count()]});
                if let Some(bind) = task["writing_sources"].as_array_mut() {
                    bind.push(source)
                }
                let n = &available[&id]["image_number"];
                if truthy(n)
                    && let Some(images) = task["images"].as_array_mut()
                    && !images.contains(n)
                {
                    images.push(n.clone())
                }
            }
        }
    }
}
fn wanted<'a>(pattern: &Regex, words: &'a str) -> Option<&'a str> {
    pattern.captures(words)?.get(1).map(|v| v.as_str())
}
pub fn missing_draft_request(units: &[Value], words: &str) -> String {
    let only = wanted(&ONLY, words);
    let drafts: HashSet<_> = units
        .iter()
        .filter(|u| truthy(&u["draft"]) && !truthy(&u["prompt"]))
        .map(|u| text(&u["kind"]))
        .collect();
    let mut titles = Vec::new();
    for u in units {
        let kind = text(&u["kind"]);
        if truthy(&u["prompt"])
            && !truthy(&u["draft"])
            && !drafts.contains(kind)
            && only.is_none_or(|s| kind.contains(s))
        {
            let label = if truthy(&u["label"]) {
                text(&u["label"])
            } else {
                kind
            };
            if !titles.contains(&label) {
                titles.push(label)
            }
        }
    }
    if titles.is_empty() {
        String::new()
    } else {
        format!(
            "{}的题目我看到了。你写的那部分也发我一下，我对着你的原句给你改。",
            titles.join("、")
        )
    }
}
pub fn units_to_tasks(units: &mut [Value], words: &str, origin: &Value) -> Vec<Value> {
    let guidance = GUIDANCE.is_match(words);
    let (only, first) = (wanted(&ONLY, words), wanted(&FIRST, words));
    let mut order = (0..units.len()).collect::<Vec<_>>();
    order.sort_by_key(|&i| {
        let k = text(&units[i]["kind"]);
        (
            !first.is_some_and(|s| k.contains(s)),
            KINDS.iter().position(|&s| s == k).unwrap_or(3),
        )
    });
    let mut tasks = Vec::new();
    for (i, idx) in order.into_iter().enumerate() {
        let u = &mut units[idx];
        if u.get("unit").is_none() {
            u["unit"] = (i + 1).into()
        }
        if u.get("origin").is_none() {
            u["origin"] = origin.clone()
        }
        if u["status"] != "pending" {
            continue;
        }
        if only.is_some_and(|s| !text(&u["kind"]).contains(s)) {
            u["status"] = "skipped_by_student".into();
            continue;
        }
        if !truthy(&u["draft"]) && !guidance && !truthy(&u["linked_guidance"]) {
            u["status"] = "仅题面".into();
            continue;
        }
        let mut images = Vec::new();
        for r in rows(&u["prompt"]).iter().chain(rows(&u["draft"])) {
            if !images.contains(&r[0]) {
                images.push(r[0].clone())
            }
        }
        tasks.push(json!({"type":u["kind"],"targets":"全文","material":u["label"],"focus":words,"unit":u,"images":images}))
    }
    tasks
}

#[cfg(test)]
mod guidance_tests {
    use super::units_to_tasks;
    use serde_json::json;

    #[test]
    fn fs_ticket_014_pure_correction_request_is_not_a_request_to_write() {
        let unit = json!({"kind":"读后续写","status":"pending","prompt":[[1,"整页"]],"draft":[]});
        for words in ["帮我批改续写", "帮我评改续写", "帮我改一下续写"] {
            let mut units = [unit.clone()];
            assert!(units_to_tasks(&mut units, words, &2.into()).is_empty(), "{words}");
            assert_eq!(units[0]["status"], "仅题面");
        }
        for words in ["帮我写续写", "帮我续写这一段", "帮我批改续写，第二段怎么设计？"] {
            let mut units = [unit.clone()];
            let tasks = units_to_tasks(&mut units, words, &2.into());
            assert_eq!(tasks.len(), 1, "{words}");
            assert_eq!(tasks[0]["focus"], words);
        }
    }
}
