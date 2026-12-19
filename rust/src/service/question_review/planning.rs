//! Keep the student's requested numbers attached to the photographed exercise they refer to.
use super::*;
use crate::{config::truthy, intake_text::quoted_text, materials::fingerprint};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

fn words(p: &Value) -> &str {
    p.get("student_text")
        .unwrap_or(&p["text"])
        .as_str()
        .unwrap_or_default()
}
fn student(p: &Value) -> bool {
    p["role"].is_null() || p["role"] == "student"
}
fn unquoted(p: &Value) -> bool {
    !quoted_text(s(p, "text")).unwrap_or(false)
}
fn own_texts(q: &Value) -> impl Iterator<Item = &Value> {
    parts(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "text" && student(p) && unquoted(p) && !truthy(&p["quoted"]))
}
fn list(v: &BTreeSet<i64>) -> String {
    v.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}
fn parse_number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

const MARKED_TASK: &str = "学生请按本篇卷面标出的错题讲解错因。";

// A request for the questions written in the margins does not make every
// corrected answer on that page a new task. Keep separately identified notes.
fn named_and_handwritten(q: &Value, tasks: &[Value]) -> BTreeSet<i64> {
    let words = own_texts(q).map(words).collect::<Vec<_>>().join(" ");
    if !matched(r"(?:卷面|试卷|卷子|卷上|纸上|照片|图上|题旁|旁边)(?:[\s\S]{0,12})(?:问题|疑问|提问)", &words)
        || matched(r"错题|错因|(?:做|答|标|画|圈)错|错的(?:题|也|都)|哪些错了", &words)
    {
        return BTreeSet::new();
    }
    let named = numbers(&words);
    let requested: BTreeSet<_> = parts(&q["reading"]["explain"]).iter().filter_map(parse_number).collect();
    if named.is_empty() || !named.is_subset(&requested) { return BTreeSet::new(); }
    let planned: BTreeSet<_> = tasks.iter().flat_map(|task| numbers(s(task, "targets"))).collect();
    if named.is_subset(&planned) { named } else { BTreeSet::new() }
}

pub fn unpictured_method_question(q: &Value, t: &Value) -> bool {
    if !matches!(s(t, "type"), "阅读理解" | "客观题方法")
        || truthy(&t["images"])
        || parts(&q["parts"])
            .iter()
            .any(|p| p["role"] != "context" && (p["kind"] == "image" || truthy(&p["quoted"])))
    {
        return false;
    }
    matched(
        r"(?:文章|题面|原文|选项)[与和及题面选项原文文章\s]*(?:未提供|未附|没发)",
        s(t, "material"),
    ) && matched("主旨词|主题词|主旨题|解题方法", s(t, "focus"))
}
pub fn followup_batch(q: &Value) -> Option<i64> {
    let ps = parts(&q["parts"]);
    if ps
        .iter()
        .any(|p| p["kind"] == "image" || truthy(&p["quoted"]) || !unquoted(p))
    {
        return None;
    }
    let text = ps
        .iter()
        .filter(|p| p["role"] == "student")
        .map(words)
        .collect::<Vec<_>>()
        .join(" ");
    if !matched(
        r"(?:^|[，,。！？?])\s*(?:老师[，,\s]*)?(?:能不能|可以|能|麻烦|请)?(?:帮我|帮忙)?(?:把)?其[他它余]的?\s*(?:空|题)(?:目)?\s*(?:也|都|再)?\s*(?:看看|看一下|讲讲|讲一下|讲解)",
        &text,
    ) || matched(
        r"这篇|这道|这张|那篇|那张|第\s*[一二三四五六七八九\d]|只[讲看问]|除了",
        &text,
    ) {
        return None;
    }
    let ids: BTreeSet<_> = parts(&q["image_catalog"])
        .iter()
        .map(|p| p["question_id"].as_i64())
        .collect();
    let last = parts(&q["history"]).last()?["id"].as_i64()?;
    (ids.len() == 1 && ids.contains(&Some(last))).then_some(last)
}
pub fn numbered_photo_tasks(
    q: &Value,
    tasks: &[Value],
    skip: &BTreeSet<i64>,
) -> Option<Vec<Value>> {
    static REQUEST: &str = r"^\s*(?:老师[，,\s]*)?(?:还有[，,\s]*)?(?:这篇(?P<kind>阅读理解|阅读|七选五|完形填空|语法填空)?[，,\s]*)?(?:请|麻烦)?(?:讲讲|讲一下|讲解|讲|看一下)?\s*(?:我(?:做)?错的)?\s*(?P<items>第?\s*\d{1,2}\s*[题空]?(?:\s*[.,，、．和]\s*第?\s*\d{1,2}\s*[题空]?)*)(?:[。！？?!])?\s*\z";
    let photos: HashMap<_, _> = parts(&q["image_catalog"])
        .iter()
        .filter(|p| p["question_id"] == q["id"])
        .filter_map(|p| {
            Some((
                p["id"].as_i64()?,
                p["image_number"].as_i64().filter(|i| *i > 0)?,
            ))
        })
        .collect();
    let mut assigned = HashMap::new();
    let mut batch = BTreeSet::new();
    for p in parts(&q["parts"]) {
        if p["role"] == "context" {
            continue;
        }
        if !student(p) {
            return None;
        }
        if p["kind"] == "image"
            && let Some(img) = p["id"].as_i64().and_then(|i| photos.get(&i))
        {
            batch.insert(*img);
            continue;
        }
        if batch.is_empty()
            || p["kind"] != "text"
            || truthy(&p["quoted"])
            || !(p["quote"].is_null()
                || p["quote"] == ""
                || p["quote"] == "{}"
                || p["quote"] == json!({}))
        {
            return None;
        }
        let txt = words(p);
        let m = rx(REQUEST).captures(txt).ok().flatten()?;
        let items = m.name("items")?.as_str();
        if matched("[.．]", items)
            && (!matched("错的|讲|[第题空]", txt) || matched(r"^\s*\d+[.．]\d+\s*\z", items))
        {
            return None;
        }
        let mut homes = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| !batch.is_disjoint(&ns(&t["images"])));
        let (idx, t) = homes.next()?;
        if homes.next().is_some()
            || assigned.contains_key(&idx)
            || ns(&t["images"]) != batch
            || !matches!(
                s(t, "type"),
                "阅读理解" | "七选五" | "完形填空" | "语法填空"
            )
        {
            return None;
        }
        if let Some(kind) = m.name("kind")
            && !s(t, "type").starts_with(kind.as_str())
        {
            return None;
        }
        let selected: BTreeSet<_> = rx(r"\d+")
            .find_iter(items)
            .flatten()
            .filter_map(|m| m.as_str().parse::<i64>().ok())
            .collect();
        let planned = numbers(s(t, "targets"));
        if !selected.is_disjoint(skip) || !selected.is_subset(&planned) {
            return None;
        }
        assigned.insert(
            idx,
            if selected == planned {
                s(t, "targets").into()
            } else {
                list(&selected)
            },
        );
        batch.clear();
    }
    if !batch.is_empty() || tasks.is_empty() || assigned.len() != tasks.len() {
        return None;
    }
    Some(
        tasks
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, mut t)| {
                t["targets"] = json!(assigned[&i]);
                t
            })
            .collect(),
    )
}
pub fn named_only_numbers(q: &Value) -> BTreeSet<i64> {
    let text: Vec<_> = own_texts(q).map(words).collect();
    let last = rx(r"(?<=[\u3400-\u9fff])\s+(?=[\u3400-\u9fff])")
        .replace_all(text.last().copied().unwrap_or_default(), "");
    if !matched(
        r"(?:^|[，,。！？!?\n])\s*(?:只|仅)(?:讲|讲解|解释)(?:我)?(?:刚才|前面|上面)?(?:问|提)(?:过|到)?的(?:那几道|这几道)?(?:错)?题[。！!\s]*$",
        &last,
    ) {
        return BTreeSet::new();
    }
    let mut named = parts(&q["reading"]["explain"])
        .iter()
        .filter_map(parse_number)
        .collect::<BTreeSet<_>>();
    if !named.is_empty() {
        named.extend(numbers(&text.join(" ")))
    }
    named
}
pub fn restrict_named_tasks(tasks: &[Value], named: &BTreeSet<i64>) -> Vec<Value> {
    tasks
        .iter()
        .cloned()
        .map(|mut t| {
            if !named.is_empty() && matched(r"^\d+(?:\s*[,，、]\s*\d+)*\z", s(&t, "targets")) {
                let plan = numbers(s(&t, "targets"));
                let keep = plan.intersection(named).copied().collect::<BTreeSet<_>>();
                let focus = numbers(s(&t, "focus"));
                if !keep.is_empty()
                    && keep != plan
                    && keep.is_subset(&focus)
                    && plan.difference(&keep).all(|n| !focus.contains(n))
                {
                    t["targets"] = json!(list(&keep))
                }
            }
            t
        })
        .collect()
}
fn reading_numbers(verified: &Value, p: &Value) -> BTreeSet<i64> {
    let Some(d) = fingerprint(p) else {
        return BTreeSet::new();
    };
    let spec = &verified["ink_reviews"][d]["阅读理解"];
    if truthy(&spec["single_exercise"]) {
        parts(&spec["printed"])
            .iter()
            .filter_map(parse_number)
            .collect()
    } else {
        BTreeSet::new()
    }
}
pub fn respect_numbered_questions(q: &Value, tasks: &[Value], verified: &Value) -> Vec<Value> {
    let text = own_texts(q).map(words).collect::<Vec<_>>().join("，");
    let named_notes = named_and_handwritten(q, tasks);
    let retained;
    let tasks = if named_notes.is_empty() {
        tasks
    } else {
        // Previously saved plans may already contain the automatic wrong-answer expansion.
        retained = tasks.iter().filter_map(|task| {
            if task["focus"] != MARKED_TASK { return Some(task.clone()); }
            let keep: BTreeSet<_> = numbers(s(task, "targets")).intersection(&named_notes).copied().collect();
            if keep.is_empty() { return None; }
            let mut selected = task.clone();
            selected["targets"] = list(&keep).into();
            Some(selected)
        }).collect::<Vec<_>>();
        &retained
    };
    let contrast = rx(r"(?i)第?\s*(\d{1,2})\s*(?:题|空)?的?\s*为什么\s*(不选|选)\s*([A-D])");
    let queries: BTreeMap<i64, String> = contrast
        .captures_iter(&text)
        .flatten()
        .filter_map(|m| Some((m[1].parse().ok()?, m[0].into())))
        .collect();
    let named = queries.keys().copied().collect::<BTreeSet<_>>();
    let explicit = !queries.is_empty()
        && rx(r"[，,、。！？?!\s]")
            .replace_all(&contrast.replace_all(&text, ""), "")
            .is_empty();
    let corr =
        rx(r"(?:需要讲的|要讲的|我问的|我想问的)是\s*第?(\d{1,2})题[，,\s]*不是\s*第?(\d{1,2})题")
            .captures(&text)
            .ok()
            .flatten()
            .and_then(|m| Some((m[2].parse::<i64>().ok()?, m[1].parse::<i64>().ok()?)));
    if !explicit && corr.is_none() {
        return tasks.to_vec();
    }
    let all: BTreeSet<_> = tasks
        .iter()
        .flat_map(|t| numbers(s(t, "targets")))
        .collect();
    let swap = corr.or_else(|| {
        let mut here = all.difference(&named);
        let mut there = named.difference(&all);
        let p = (*here.next()?, *there.next()?);
        (here.next().is_none() && there.next().is_none()).then_some(p)
    });
    let photos: BTreeMap<_, _> = parts(&q["image_catalog"])
        .iter()
        .filter_map(|p| Some((p["image_number"].as_i64().filter(|i| *i != 0)?, p)))
        .collect();
    let mut out = vec![];
    for mut t in tasks.iter().cloned() {
        if t["type"] != "阅读理解" {
            out.push(t);
            continue;
        }
        let mut nums = numbers(s(&t, "targets"));
        if let Some((from, to)) = swap
            && nums.contains(&from)
            && tasks
                .iter()
                .filter(|t| numbers(s(t, "targets")).contains(&from))
                .count()
                == 1
        {
            nums.remove(&from);
            nums.insert(to);
            t["targets"] = json!(list(&nums));
            let focus = nums
                .iter()
                .filter_map(|n| queries.get(n).map(String::as_str))
                .collect::<Vec<_>>()
                .join("；");
            t["focus"] = json!(if focus.is_empty() { &text } else { &focus });
        }
        let selected: Vec<_> = parts(&t["images"])
            .iter()
            .filter_map(|i| photos.get(&i.as_i64()?).copied())
            .collect();
        if let [photo] = selected.as_slice() {
            let known = reading_numbers(verified, photo);
            if !known.is_empty() {
                let mut requested = named.clone();
                if let Some((_, to)) = corr {
                    requested.insert(to);
                }
                let mut missing = nums
                    .intersection(&requested)
                    .filter(|n| !known.contains(n))
                    .copied()
                    .collect::<BTreeSet<_>>();
                for n in missing.clone() {
                    let hits: Vec<_> = photos
                        .iter()
                        .filter(|(_, p)| {
                            p["question_id"] == photo["question_id"]
                                && **p != *photo
                                && printed(s(p, "text")).contains_key(&n)
                        })
                        .map(|(i, _)| *i)
                        .collect();
                    if !hits.is_empty() {
                        missing.remove(&n);
                        let mut imgs = ns(&t["images"]);
                        imgs.extend(hits);
                        t["images"] = json!(imgs);
                    }
                }
                if !missing.is_empty() {
                    t["unlocated_requests"] = json!(missing);
                    t["visible_reading_numbers"] = json!(known);
                }
            }
        }
        out.push(t);
    }
    out
}
pub(crate) fn same_label(a: &str, b: &str) -> bool {
    let clean = |s: &str| {
        rx(r"[^a-z0-9\u3400-\u9fff]")
            .replace_all(&s.to_lowercase(), "")
            .into_owned()
    };
    let a = clean(a);
    let b = clean(b);
    !a.is_empty()
        && !b.is_empty()
        && (a == b
            || (a.chars().count().min(b.chars().count()) >= 6
                && (a.contains(&b) || b.contains(&a))))
}
fn belongs(t: &Value, mat: &Value) -> bool {
    let title = s(t, "material");
    same_label(title, s(mat, "material"))
        || parts(&mat["aliases"])
            .iter()
            .filter_map(Value::as_str)
            .any(|a| title.to_lowercase().contains(&a.to_lowercase()))
}
pub fn bind_marked_tasks(
    q: &Value,
    tasks: &[Value],
    skip: &BTreeSet<i64>,
    whole_batch: Option<i64>,
) -> Vec<Value> {
    let text = parts(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "text" && student(p) && unquoted(p))
        .map(words)
        .collect::<Vec<_>>()
        .join(" ");
    if whole_batch.is_none() {
        let requested = if q["reading"].is_null() {
            matched(
                r"(?:这几道|这几题|这些|所有|全部|哪些)[^。！？?]{0,20}(?:错因|错的|做错|为什么错)",
                &text,
            ) && !matched("只讲|只看|只问|不用讲|不需要", &text)
        } else {
            truthy(&q["reading"]["find_wrong"])
        };
        if !requested
            || !named_and_handwritten(q, tasks).is_empty()
            || !named_only_numbers(q).is_empty()
            || matched(
                r"(?:只|仅)(?:想|要)?(?:看|讲|问)(?:一下)?\s*(?:第?\s*\d|这[一两几]?道|这一?题)",
                &text,
            )
        {
            return tasks.to_vec();
        }
    }
    let qid = whole_batch.or_else(|| q["id"].as_i64());
    let photos: Vec<_> = parts(&q["image_catalog"])
        .iter()
        .filter(|p| p["question_id"].as_i64() == qid)
        .collect();
    let by_id: HashMap<_, _> = photos
        .iter()
        .filter_map(|p| Some((p["id"].as_i64()?, *p)))
        .collect();
    let graded: HashMap<_, _> = parts(&q["grading"]["images"])
        .iter()
        .filter(|p| p["status"] == "GRADED")
        .filter_map(|p| Some((p["message_id"].as_i64()?, parts(&p["materials"]))))
        .collect();
    let chosen: BTreeSet<_> = parts(&q["reading"]["explain"]).iter().filter_map(parse_number).collect();
    let everything = matched(
        "其他|其它|其余|剩下|别的|还有(?:哪些|什么)|都讲|都看|全部|所有|错题|错的|错了的|错哪|错在|[哪那][里儿些]错|[做答选]错|打叉|标红|红笔|圈出|尤其|特别|重点|主要",
        &text,
    );
    let mut out = tasks.to_vec();
    let mut seen = HashSet::new();
    let mut reviewed_titles: HashMap<usize, String> = HashMap::new();
    for &photo in &photos {
        let source = photo["crop_source_id"]
            .as_i64()
            .and_then(|n| by_id.get(&n).copied())
            .unwrap_or(photo);
        let Some(id) = source["id"].as_i64() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let equivalent: BTreeSet<_> = photos
            .iter()
            .filter(|p| {
                p["id"] == photo["id"]
                    || p["id"] == source["id"]
                    || truthy(&source["image_path"]) && p["image_path"] == source["image_path"]
            })
            .filter_map(|p| p["image_number"].as_i64())
            .collect();
        let d = fingerprint(source).unwrap_or_default();
        let reviewed = parts(&SPEC["paper_marks"][d]);
        if whole_batch.is_some() && reviewed.is_empty() {
            continue;
        }
        let mats = if !reviewed.is_empty() {
            reviewed
        } else {
            graded
                .get(&id)
                .filter(|m| !m.is_empty())
                .or_else(|| photo["id"].as_i64().and_then(|id| graded.get(&id)))
                .copied()
                .unwrap_or_default()
        };
        for mat in mats {
            let title = s(mat, "material").trim();
            let kind = s(mat, "type");
            if title.is_empty() || !matches!(kind, "语法填空" | "完形填空" | "阅读理解" | "七选五")
            {
                continue;
            }
            let wrong: BTreeSet<_> = parts(&mat["items"])
                .iter()
                .filter(|i| i["mark"] == "错")
                .filter_map(|i| parse_number(&i["number"]))
                .filter(|n| *n >= 0 && !skip.contains(n))
                .collect();
            if wrong.is_empty() {
                continue;
            }
            let page: Vec<_> = out
                .iter()
                .enumerate()
                .filter(|(_, t)| t["type"] == kind && !equivalent.is_disjoint(&ns(&t["images"])))
                .map(|(i, _)| i)
                .collect();
            let mut named: Vec<_> = page
                .iter()
                .copied()
                .filter(|i| belongs(&out[*i], mat))
                .collect();
            if !reviewed.is_empty() && named.is_empty() {
                named = out
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| {
                        t["type"] == kind && reviewed_titles.get(i).is_some_and(|s| s == title)
                    })
                    .map(|(i, _)| i)
                    .collect();
            }
            let idx = if named.len() == 1 {
                named[0]
            } else if mats.len() == 1 && page.len() == 1 {
                page[0]
            } else if page.iter().any(|i| {
                !mats
                    .iter()
                    .filter(|m| truthy(&m["material"]))
                    .any(|m| belongs(&out[*i], m))
            }) || !named.is_empty()
            {
                continue;
            } else {
                out.push(json!({"type":kind,"material":title,"targets":"","images":[source["image_number"]],"focus":MARKED_TASK}));
                out.len() - 1
            };
            let t = &mut out[idx];
            if !reviewed.is_empty() {
                reviewed_titles.insert(idx, title.into());
                if s(t, "material").trim().is_empty() {
                    t["material"] = json!(title)
                }
                if let Some(img) = source["image_number"].as_i64() {
                    let mut imgs = ns(&t["images"]);
                    if imgs.insert(img) {
                        t["images"] = json!(imgs);
                    }
                }
            }
            if whole_batch.is_some() {
                t["targets"] = json!("全部可见题");
                if t["focus"] == MARKED_TASK {
                    t["focus"] = json!("学生请把同批的其他空也讲解。")
                }
            } else if !matched("全部|整篇|所有", s(t, "targets")) {
                let mut more = numbers(s(t, "targets"));
                // A student who lists the questions has chosen them: the plan follows the list,
                // and a mark misread on the page must not add one they got right (ticket 875).
                let listed = reviewed.is_empty()
                    && whole_batch.is_none()
                    && !everything
                    && more.intersection(&chosen).count() * 2 >= more.len().max(1);
                more.extend(wrong.iter().filter(|n| !listed || chosen.contains(n)));
                t["targets"] = json!(list(&more));
            }
        }
    }
    out
}
