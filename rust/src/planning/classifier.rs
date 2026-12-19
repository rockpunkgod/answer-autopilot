//! Build the real planning request and apply its response to the same photo catalogue.
use super::*;
use crate::{
    completion::wire_json,
    config::truthy,
    intake_text::{quoted_text, settled_numbers},
    local_intent, materials,
    model_prompts::{CLASSIFY, PlanningOrder},
    service::question_review as photo,
    worker::writing,
};
use answer_vision::{
    checked_papers, detector::PageOcr, photo_fragments, printed_choices, reading_print,
    writing::binding,
};

const REVIEW: &str = include_str!("../../resources/batch_plan_review.txt");
mod counted;
pub(crate) mod coverage;
mod found;
mod later;
mod margin;
pub mod passage_pages;
mod remaining;
fn own(p: &Value) -> &str {
    s(p.get("student_text").unwrap_or(&p["text"]))
}
fn nums(v: &Value) -> BTreeSet<u32> {
    items(v)
        .iter()
        .filter_map(|v| v.as_u64().and_then(|n| n.try_into().ok()))
        .collect()
}
fn selected(tasks: &[Value]) -> BTreeSet<i64> {
    tasks
        .iter()
        .flat_map(|t| items(&t["images"]))
        .filter_map(Value::as_i64)
        .collect()
}
fn named_targets(tasks: &[Value]) -> Result<String, String> {
    let mut ns = BTreeSet::new();
    for t in tasks {
        ns.extend(named(s(&t["targets"]))?)
    }
    Ok(targets(&ns))
}
fn batch(scope: &str) -> bool {
    matches!(scope, "all_batch" | "remaining_batch")
}

fn recover_split_questions(q: &Value, task: &mut Value) -> bool {
    const MARKER: &str = "【缺题目页：";
    let focus = s(&task["focus"]);
    let Some((before, scope)) = focus.split_once(MARKER) else {
        return false;
    };
    let Some((scope, after)) = scope.split_once('】') else {
        return false;
    };
    static NUMBER_LIST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:第\s*)?\d{1,3}(?:\s*题)?(?:\s*[,，、和及–—~至到-]\s*(?:第\s*)?\d{1,3}(?:\s*题)?)*\s*$").unwrap()
    });
    if task["type"] != "阅读理解" || !NUMBER_LIST.is_match(scope) {
        return false;
    }
    let pages = crate::brain::turns::selected(q, task);
    let mut remaining = named(scope).unwrap_or_default();
    if scope
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .any(|s| !s.parse::<u32>().is_ok_and(|n| remaining.contains(&n)))
    {
        return false;
    }
    let mut recovered = Vec::new();
    remaining.retain(|&n| {
        let mut hits = pages
            .windows(2)
            .filter_map(|pair| reading_print::split_question(pair[0], pair[1], &q["grading"], n));
        if let Some(sentence) = hits.next()
            && hits.all(|other| other == sentence)
        {
            recovered.push((n, sentence));
            return false;
        }
        true
    });
    if recovered.is_empty() {
        return false;
    }
    let marker = if remaining.is_empty() {
        "【无需补题目页】".to_owned()
    } else {
        format!("{MARKER}{}】", targets(&remaining))
    };
    task["focus"] = format!("{before}{marker}{after}").into();
    for (n, sentence) in recovered {
        task["recovered"][n.to_string()] = json!({"sentence":sentence});
        if let Some(unlocated) = task
            .get_mut("unlocated_requests")
            .and_then(Value::as_array_mut)
        {
            unlocated.retain(|v| *v != n);
        }
    }
    true
}

fn unscoped_photo_request(q: &Value) -> bool {
    static SUBSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[一二两俩三四五六七八九十几\d]\s*[个道题空处]|[这那]\s*[道题空几两俩]|[圈划勾标]|红笔|打叉")
            .unwrap()
    });
    let mut current = items(&q["parts"]).iter().filter(|p| {
        (p["role"].is_null() || p["role"] == "student")
            && (p["question_id"].is_null() || p["question_id"] == q["id"])
    });
    current.clone().any(|p| p["kind"] == "image")
        && !current.any(|p| {
            if p["kind"] != "text" {
                return false;
            }
            // Resolved quote replies carry the student's own words separately.
            let words = own(p);
            (p["student_text"].is_string()
                || !truthy(&p["quoted"]) && !quoted_text(words).unwrap_or(true))
                && (SUBSET.is_match(words) || named(words).is_ok_and(|ns| !ns.is_empty()))
        })
}

pub(crate) fn review_ungraded_batch(q: &Value, kind: &str, pointed: bool) -> bool {
    let read = &q["reading"];
    read["find_wrong"] == true
        && items(&read["explain"]).is_empty()
        && read["writing"] != true
        && is_objective(kind)
        && !truthy(&q["resend"])
        && !q["intent"]["material_source_question_id"].is_i64()
        && !pointed
        && unscoped_photo_request(q)
        && crate::brain::marking::wrong_numbers(q, &Value::Null, "", None).is_empty()
}

fn parse_raw(raw: &str) -> (Value, String) {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        return (v, raw.to_string());
    }
    let v = raw
        .find('{')
        .zip(raw.rfind('}'))
        .filter(|(a, b)| a <= b)
        .and_then(|(a, b)| serde_json::from_str::<Value>(&raw[a..=b]).ok())
        .unwrap_or_else(|| json!({}));
    let text = wire_json(&v);
    (v, text)
}

fn requested_plan(binding: &Value, planned: &Value) -> Value {
    let source = &binding["source_question_id"];
    let current = items(&binding["materials"]);
    let targets = current
        .iter()
        .map(|m| s(&m["text"]))
        .collect::<Vec<_>>()
        .join("、");
    let requests = items(&binding["student_requests"])
        .iter()
        .map(|p| s(&p["text"]))
        .collect::<Vec<_>>()
        .join("；");
    let goal = if requests.is_empty() {
        s(&binding["invitation"])
    } else {
        &requests
    };
    let explicit = route("其他英语问题", goal, None);
    static WRITE_LETTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:写|撰写|起草|润色|修改)[^，,。；;！？!?\n]{0,12}(?:邮件|书信|演讲稿|邀请信|建议信|感谢信|申请信|道歉信)").unwrap()
    });
    let writing_kind = if is_writing(explicit) {
        Some(explicit)
    } else if WRITE_LETTER.is_match(goal) {
        Some("应用文")
    } else {
        None
    };
    let separately_objective = ["阅读理解", "完形填空", "七选五", "语法填空", "听力", "选择题"]
        .iter()
        .any(|name| goal.contains(name));
    let kind = route(s(&planned["type"]), goal, None);
    let mut tasks = clean_tasks(&planned["tasks"], kind, &targets, None);
    let single = tasks.len() == 1;
    for task in &mut tasks {
        // The invitation already binds the original question. A model's per-task
        // label must not turn an explicitly writing-only materials request into reading.
        if let Some(writing_kind) = writing_kind
            && !separately_objective
            && !is_writing(s(&task["type"]))
        {
            task["type"] = writing_kind.into();
            task["writing_sources"] = json!([]);
        }
        if single || !current.iter().any(|m| m["text"] == task["targets"]) {
            task["targets"] = targets.clone().into();
        }
        task["focus"] =
            format!("学生上轮所求：{goal}。结合老师的邀请，将这一要求用于本轮材料。").into();
        task["images"] = json!([]);
        task["request_ids"] = current
            .iter()
            .map(|m| m["id"].clone())
            .collect::<Vec<_>>()
            .into();
    }
    deduplicate_reading_tasks(&mut tasks);
    let kind = tasks.first().map_or(kind, |t| s(&t["type"]));
    let missing = truthy(&binding["requires_passage"]) && truthy(&binding["terms_without_source"]);
    json!({"needs_answer":true,"type":kind,"targets":targets,"tasks":tasks,
        "reason":"学生补交了上一轮明确邀请的学习材料","context_missing":missing,
        "context_plan":{"scope":"specific","source_question_ids":[source],"coverage":[]}})
}
fn prior_tasks(q: &Value, tasks: &mut [Value]) -> Result<(), String> {
    if items(&q["parts"]).iter().any(|p| p["kind"] == "image") {
        return Ok(());
    }
    let mut previous = vec![];
    for h in items(&q["history"]).iter().rev() {
        let mut plan: Value = serde_json::from_str(s(&h["plan"])).unwrap_or_default();
        if plan.is_object() {
            plan = plan["tasks"].take()
        }
        let context: Value = serde_json::from_str(s(&h["context_plan"])).unwrap_or_default();
        let catalog_ids = items(&context["catalog_ids"]);
        for task in items(&plan).iter().filter(|t| is_objective(s(&t["type"]))) {
            let page_ids: HashSet<_> = items(&task["images"])
                .iter()
                .filter_map(|n| {
                    let index = usize::try_from(n.as_u64()?.checked_sub(1)?).ok()?;
                    catalog_ids.get(index)?.as_i64()
                })
                .collect();
            previous.push((task.clone(), page_ids));
        }
        if !truthy(&plan) && is_objective(s(&h["kind"])) {
            previous.push((
                json!({"type":h["kind"],"targets":field(&h["targets"],"")}),
                HashSet::new(),
            ));
        }
    }
    for task in tasks {
        let ns = named(s(&task["targets"]))?;
        if ns.is_empty() || is_writing(s(&task["type"])) {
            continue;
        }
        let has_images = !items(&task["images"]).is_empty();
        let page_ids: HashSet<_> = crate::brain::turns::selected(q, task)
            .into_iter()
            .filter_map(|p| p["id"].as_i64())
            .collect();
        // Numbers repeat across papers. Compare the message IDs because image
        // numbers are local to each plan's catalogue.
        for (old, old_page_ids) in &previous {
            if (!has_images || !page_ids.is_disjoint(old_page_ids))
                && ns.is_subset(&named(&field(&old["targets"], ""))?)
            {
                task["type"] = old["type"].clone();
                break;
            }
        }
    }
    Ok(())
}

fn deduplicate_reading_tasks(tasks: &mut Vec<Value>) {
    let mut seen = Vec::new();
    tasks.retain(|task| {
        if task["type"] != "阅读理解" {
            return true;
        }
        if seen.contains(task) {
            return false;
        }
        seen.push(task.clone());
        true
    });
}

fn exclude_quoted(tasks: Vec<Value>, text: &str, quoted: &str) -> Result<Vec<Value>, String> {
    static POINT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("这里|这个空|这句|这题|那里|上面|刚才|你说").unwrap());
    let only = named(quoted)?
        .difference(&named(text)?)
        .copied()
        .collect::<BTreeSet<_>>();
    if only.is_empty() || POINT.is_match(text) {
        return Ok(tasks);
    }
    let mut kept = Vec::new();
    for mut task in tasks {
        let ns = named(s(&task["targets"]))?;
        if !ns.is_empty() && ns.is_subset(&only) {
            continue;
        }
        if !ns.is_disjoint(&only) {
            task["targets"] = targets(&ns.difference(&only).copied().collect()).into();
        }
        kept.push(task)
    }
    if kept.is_empty() {
        let k = route("其他英语问题", text, None);
        let mut t =
            json!({"type":k,"material":"","targets":"全部","images":[],"focus":trim_to(text,300)});
        if is_writing(k) {
            t["writing_sources"] = json!([])
        }
        kept.push(t);
    }
    Ok(kept)
}
pub fn ink_notes(photos: &[Value], bank: &Value, wanted: &BTreeSet<u32>) -> String {
    let mut lines = Vec::new();
    for p in photos {
        let digest = checked_papers::page_digest(p);
        let Some(c) = items(bank)
            .iter()
            .rev()
            .find(|b| b["photo"] == digest)
            .and_then(|v| v["unclear_corrections"].as_object())
        else {
            continue;
        };
        for (n, v) in c {
            if wanted.is_empty() || n.parse::<u32>().is_ok_and(|n| wanted.contains(&n)) {
                lines.push(format!(
                    "图{}完形第{n}题：黑笔原选 {}，红笔订正未能辨清。",
                    p["image_number"],
                    s(v)
                ));
            }
        }
    }
    lines.join("\n")
}
pub struct Planner<'a> {
    pub order: &'a PlanningOrder,
    pub verified: &'a Value,
    pub cloze: &'a Value,
    pub ocr: &'a mut PageOcr,
}
impl Planner<'_> {
    /// The callback receives the exact messages, timeout and purpose before model transport.
    pub fn classify(
        &mut self,
        q: &Value,
        chat: impl FnMut(&[Value], u64, Option<&str>) -> Result<String, String>,
    ) -> Result<Value, String> {
        Self::classify_catalog(
            q,
            self.order,
            self.verified,
            self.cloze,
            Some(self.ocr),
            chat,
        )
    }

    /// Plan from catalogue text and grading, supplementing the text when OCR is available.
    pub fn classify_catalog(
        q: &Value,
        order: &PlanningOrder,
        verified: &Value,
        cloze: &Value,
        mut ocr: Option<&mut PageOcr>,
        mut chat: impl FnMut(&[Value], u64, Option<&str>) -> Result<String, String>,
    ) -> Result<Value, String> {
        let bound = crate::worker::requested_material::scope(q);
        let q = bound.as_ref().unwrap_or(q);
        let makeup = q["context_plan"]["remaining_makeup"] == true;
        if !makeup
            && let Some(plan) = local_intent::corrected_choice_plan(q)
                .or_else(|| checked_papers::wrong_batches::plan(q))
                .or_else(|| checked_papers::photo_only_plan(verified, q))
        {
            return Ok(plan);
        }
        let parts = items(&q["parts"]);
        let read = &q["reading"];
        let current_id = parts
            .iter()
            .filter(|p| p["kind"] == "image" && p["role"] != "context")
            .filter_map(|p| p["id"].as_i64())
            .collect::<HashSet<_>>();
        let current_photos = items(&q["image_catalog"])
            .iter()
            .filter(|p| p["id"].as_i64().is_some_and(|i| current_id.contains(&i)))
            .cloned()
            .collect::<Vec<_>>();
        let mut material = match crate::worker::requested_material::guidance(q) {
            Some(context) => format!(
                "{context}\n本次学生消息（含 ID）：{}",
                q["intent"]["requested_material"]["materials"]
            ),
            None => materials::material(q, Some(order), verified).map_err(|e| e.to_string())?,
        };
        let scan = if !truthy(&read["writing"])
            && !truthy(&q["resend"])
            && photo_pointer::has_pointer(q)
            && let Some(engine) = ocr.as_deref_mut()
        {
            let scan = photo_pointer::read(q, engine);
            photo_pointer::add_notes(q, &scan, &mut material);
            scan
        } else {
            photo_pointer::Scan::default()
        };
        let points = &scan.points;
        let ink = ink_notes(&current_photos, cloze, &BTreeSet::new());
        if !ink.is_empty() {
            material.push('\n');
            material.push_str(&ink)
        }
        let layout = gap::sections(&current_photos)?;
        if !layout.is_empty() {
            material.push_str("\n\n本批原卷按印刷题干、七选五标题及共用选项确认的题型分界（讲解范围仍按学生原话）：\n");
            material.push_str(
                &layout
                    .iter()
                    .map(|o| {
                        format!(
                            "图{} {}：{}",
                            o.pages
                                .iter()
                                .map(i64::to_string)
                                .collect::<Vec<_>>()
                                .join("/"),
                            o.kind,
                            targets(&o.numbers)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        if !current_photos.is_empty()
            && !truthy(&read["writing"])
            && let Some(engine) = ocr.as_deref_mut()
        {
            let w = parts
                .iter()
                .filter(|p| p["kind"] == "text" && p["role"] != "context")
                .map(own)
                .collect::<Vec<_>>()
                .join(" ");
            let wanted = named(&w)?
                .difference(&nums(&read["skip"]))
                .map(|v| *v as i32)
                .collect::<HashSet<_>>();
            let extra = reading_print::supplement(
                engine,
                &current_photos,
                &wanted,
                items(&q["cleaned_images"]),
                true,
            );
            if !extra.is_empty() {
                material.push_str("\n\n");
                material.push_str(&extra);
                material.push_str("\n按图片编号合并两次识别。同篇原文、所问题干及选项已经齐全时，context_missing 填 false。")
            }
        }
        let mut messages = vec![
            json!({"role":"system","content":CLASSIFY}),
            json!({"role":"user","content":material}),
        ];
        let (mut v, initial) = parse_raw(&chat(&messages, 120, None)?);
        if !makeup && let Some(binding) = q["intent"].get("requested_material") {
            // The student's delivery of the requested material fixes the scope even if the
            // model returns an empty plan, a batch request or a generic request for photos.
            return Ok(requested_plan(binding, &v));
        }
        if !v.is_object() {
            return Err("判型模型的返回内容不是工单对象".into());
        }
        let words = parts
            .iter()
            .filter(|p| p["kind"] != "image")
            .map(own)
            .collect::<Vec<_>>()
            .join("\n");
        let declared = field(&v["type"], "");
        let kind = route(&declared, &words, read["writing"].as_bool());
        let mut target = field(&v["targets"], "全部");
        let fallback;
        let catalog = if truthy(&q["image_catalog"]) {
            items(&q["image_catalog"])
        } else {
            fallback = parts
                .iter()
                .filter(|p| p["kind"] == "image")
                .cloned()
                .collect::<Vec<_>>();
            &fallback
        };
        let mut scope = match s(&v["scope"]) {
            "new" => "new",
            "all_batch" => "all_batch",
            "remaining_batch" => "remaining_batch",
            _ => "specific",
        };
        let prev = &q["context_plan"];
        let resend = &q["resend"];
        if truthy(&q["cleaned_images"]) && batch(s(&prev["scope"])) {
            scope = s(&prev["scope"])
        }
        if truthy(&resend["whole"]) && scope != "specific" && words.trim().is_empty() {
            scope = "specific"
        }
        let mut available = catalog
            .iter()
            .filter_map(|p| p["question_id"].as_i64())
            .collect::<BTreeSet<_>>();
        if is_writing(kind) {
            available.extend(items(&q["history"]).iter().filter_map(|h| h["id"].as_i64()))
        }
        let valid = |v: &Value| {
            items(v)
                .iter()
                .filter_map(Value::as_i64)
                .filter(|i| available.contains(i))
                .collect::<BTreeSet<_>>()
        };
        let mut sources = valid(&v["source_question_ids"]);
        let continuing = if truthy(resend) {
            None
        } else {
            photo::followup_batch(q)
        };
        if continuing.is_some() && matches!(scope, "new" | "specific") {
            scope = "all_batch"
        }
        let can_scope = continuing.is_none() && !truthy(resend) && !batch(s(&prev["scope"]));
        let individually_located = can_scope && photo_pointer::individual_requests(q, points);
        let clarifying = can_scope && scan.needs_number(q);
        let pointer_source = q["intent"]["material_source_question_id"].as_i64();
        let late = prev["late_original"] == true;
        let review_ungraded_batch =
            !late && review_ungraded_batch(q, kind, clarifying || individually_located);
        if makeup {
            scope = "remaining_batch";
        } else if late || pointer_source.is_some() || clarifying || individually_located && batch(scope) {
            scope = "specific";
        } else if review_ungraded_batch {
            scope = "all_batch";
        }
        if batch(scope) {
            messages.push(json!({"role":"assistant","content":initial.clone()}));
            let review = if makeup {
                format!(
                    "{REVIEW}\n本次补讲由程序比对上次范围。先列原单所有篇目和每篇全部可辨题号，包括已经讲过的；同篇尽量沿用此前材料名称。每个任务核对学生答案。原单任务：{}",
                    prev["delivered_tasks"]
                )
            } else if review_ungraded_batch {
                format!(
                    "{REVIEW}\n没判出错题，按整批讲。请在各篇任务的 focus 中要求逐题核对学生所写答案和正确答案，扣除学生明确已懂的题。"
                )
            } else {
                REVIEW.to_owned()
            };
            messages.push(json!({"role":"user","content":review}));
            let revised: Value =
                serde_json::from_str(&chat(&messages, 180, Some("batch_plan_review"))?)
                    .map_err(|e| e.to_string())?;
            if revised["tasks"].is_array() && truthy(&revised["tasks"]) {
                v["tasks"] = revised["tasks"].clone();
                sources = valid(&revised["source_question_ids"]);
                v["coverage"] = revised
                    .get("coverage")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
            } else if makeup {
                return Err("补讲整批复核未返回任务，请重新规划".into());
            }
        }
        let mut tasks = clean_tasks(&v["tasks"], kind, &target, read["writing"].as_bool());
        for t in &mut tasks {
            if let Some(ns) = t["images"].as_array_mut() {
                ns.retain(|n| {
                    n.as_u64()
                        .is_some_and(|n| n > 0 && n <= catalog.len() as u64)
                });
            }
        }
        let mut plain = vec![];
        let mut quotes = vec![];
        for p in parts.iter().filter(|p| p["kind"] == "text") {
            if quoted_text(s(&p["text"])).map_err(|e| e.to_string())? {
                quotes.push(s(&p["text"]))
            } else {
                plain.push(own(p))
            }
        }
        let plain = plain.join(" ");
        tasks = exclude_quoted(tasks, &plain, &quotes.join(" "))?;
        prior_tasks(q, &mut tasks)?;
        tasks = quoted::resolve(q, tasks)?;
        if let Some(id) = continuing
            && scope == "all_batch"
        {
            tasks = photo::bind_marked_tasks(q, &tasks, &BTreeSet::new(), Some(id));
            sources.insert(id);
        }
        let associate = |ids: &BTreeSet<i64>| {
            catalog
                .iter()
                .filter(|p| p["image_number"].as_i64().is_some_and(|n| ids.contains(&n)))
                .filter_map(|p| p["question_id"].as_i64())
                .collect::<BTreeSet<_>>()
        };
        let mut selected_ids = selected(&tasks);
        sources.extend(associate(&selected_ids));
        if makeup || batch(scope) && truthy(&q["cleaned_images"]) {
            sources.extend(valid(&prev["source_question_ids"]));
        }
        sources.extend(pointer_source);
        binding::bind_writing_tasks(
            q,
            &mut tasks,
            scope,
            &sources.iter().copied().collect::<Vec<_>>(),
            |q| writing::request_parts(q).into_iter().cloned().collect(),
        );
        for t in &mut tasks {
            if answer_vision::writing::followup::restore(q, t) && scope == "new" {
                scope = "specific";
            }
        }
        if tasks.iter().any(|t| t.get("writing_history").is_some()) {
            selected_ids = selected(&tasks);
            if tasks.iter().all(|t| t.get("writing_history").is_some()) {
                sources = tasks
                    .iter()
                    .flat_map(|t| items(&t["writing_history"]))
                    .filter_map(Value::as_i64)
                    .collect();
                sources.extend(q["id"].as_i64())
            }
        }
        if batch(scope) {
            let mut coverage = items(&v["coverage"])
                .iter()
                .filter(|p| p.is_object())
                .cloned()
                .collect::<Vec<_>>();
            for p in catalog {
                let n = &p["image_number"];
                if crate::intake_text::sticker_image(p) {
                    continue;
                }
                if !p["question_id"]
                    .as_i64()
                    .is_some_and(|id| sources.contains(&id))
                    || n.as_i64().is_some_and(|v| selected_ids.contains(&v))
                {
                    continue;
                }
                if truthy(&p["crop_source_id"])
                    && catalog.iter().any(|src| {
                        src["id"] == p["crop_source_id"]
                            && src["image_number"]
                                .as_i64()
                                .is_some_and(|n| selected_ids.contains(&n))
                    })
                {
                    continue;
                }
                let entry = coverage.iter().find(|c| c["image"] == *n);
                if entry.is_some_and(|e| {
                    s(&e["note"]).contains("重复") || s(&e["note"]).contains("重发")
                }) {
                    continue;
                }
                // The page is missing here, not on the student's photo.
                let gap = if crate::originals::only_tile(p) {
                    "认不出的题按【看不清】处理"
                } else {
                    "题面确实缺失时明确请学生补全"
                };
                let kind = match later::kinds_of(q, p)[..] {
                    [only] => only,
                    _ => kind,
                };
                tasks.push(json!({"type":kind,"material":format!("图片{n}中尚未覆盖的材料"),"targets":"全部可见题","images":[n],"focus":format!("整批覆盖检查发现此图未分配任务，请覆盖图中材料；{gap}，不能编造。")}));
                if entry.is_none() {
                    coverage.push(json!({"image":n,"materials":[],"note":"规划遗漏图片，已追加逐图讲解任务；未识别内容须说明缺口。"}))
                }
            }
            v["coverage"] = coverage.into();
            target = if scope == "all_batch" {
                "整批全部题"
            } else {
                "整批尚未讲解题"
            }
            .into();
        }
        let mut current = catalog
            .iter()
            .filter(|p| p["question_id"] == q["id"])
            .filter_map(|p| p["image_number"].as_i64())
            .filter(|n| *n != 0)
            .collect::<Vec<_>>();
        current.sort_unstable();
        let (mut asked, settled) = if truthy(read) {
            (
                nums(&read["explain"]),
                nums(&read["skip"])
                    .difference(&nums(&read["scoped_skip"]["numbers"]))
                    .copied()
                    .collect::<BTreeSet<_>>(),
            )
        } else {
            let settled = settled_numbers(&plain).map_err(|e| e.to_string())?;
            (
                named(&plain)?.difference(&settled).copied().collect(),
                settled,
            )
        };
        if truthy(resend) {
            asked.extend(nums(&resend["numbers"]))
        }
        let skipped = settled.difference(&asked).copied().collect();
        tasks = drop_numbers(&tasks, &skipped)?;
        if truthy(&resend["whole"]) {
            tasks = drop_numbers(
                &tasks,
                &nums(&resend["delivered"])
                    .difference(&asked)
                    .copied()
                    .collect(),
            )?;
            if words.trim().is_empty() {
                let subset = tasks
                    .iter()
                    .filter(|t| {
                        items(&t["images"])
                            .iter()
                            .any(|v| v.as_i64().is_some_and(|n| current.contains(&n)))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if !subset.is_empty() {
                    tasks = subset
                }
            }
        }
        tasks = if !layout.is_empty() && selected(&tasks).iter().all(|n| current.contains(n)) {
            gap::place(&tasks, &asked, &layout)
        } else {
            place_numbers(&tasks, &asked, &current)?
        };
        if !batch(scope) && !truthy(resend) {
            tasks = photo::bind_photo_requests(q, &tasks, &mut Vec::new());
            photo_fragments::bind_cloze_pages(q, &mut tasks, |t| {
                named(t)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|n| n as i32)
                    .collect()
            });
            let skipped = skipped.iter().copied().map(i64::from).collect();
            let numbered = photo::numbered_photo_tasks(q, &tasks, &skipped);
            let explicit = numbered.is_some();
            let marked =
                numbered.unwrap_or_else(|| photo::bind_marked_tasks(q, &tasks, &skipped, None));
            let marked = photo::restrict_named_tasks(&marked, &photo::named_only_numbers(q));
            if explicit || marked != tasks {
                tasks = marked;
                target = named_targets(&tasks)?;
            }
            sources.extend(associate(&selected(&tasks)));
        }
        if truthy(resend) {
            ensure_numbers(
                &mut tasks,
                &nums(&resend["numbers"]),
                s(&resend["kind"]),
                &current,
            )?
        }
        let before = selected(&tasks);
        tasks = tasks
            .iter()
            .map(|t| printed_choices::bind_gap_options(q, t))
            .collect();
        let mut spilled = &selected(&tasks) - &before;
        if !batch(scope) && !truthy(resend) {
            let revised = photo::respect_numbered_questions(q, &tasks, verified);
            if revised != tasks {
                tasks = revised;
                target = named_targets(&tasks)?;
            }
        }
        let pointed = !batch(scope)
            && !truthy(resend)
            && (individually_located || !truthy(&read["find_wrong"]))
            && !clarifying
            && photo_pointer::bind(q, points, &skipped, &mut tasks, kind);
        if clarifying {
            scan.clarify(q, &mut tasks, kind, &skipped);
            sources = associate(&selected(&tasks));
            v["coverage"] = json!([]);
        }
        // A repeated entry for one page must not satisfy the requested count.
        deduplicate_reading_tasks(&mut tasks);
        let corrected_margin = !batch(scope)
            && !pointed
            && !individually_located
            && !clarifying
            && !truthy(resend)
            && pointer_source.is_none()
            && asked.is_empty()
            && skipped.is_empty()
            && is_objective(kind)
            && margin::bind(q, &current_photos, &mut tasks);
        let mut recovered_margin = false;
        if !batch(scope)
            && !pointed
            && !clarifying
            && !truthy(resend)
            && pointer_source.is_none()
            && kind == "阅读理解"
            && let Some(engine) = ocr
            && let Some(extra) = counted::missing(q, &tasks, &current_photos, |page| {
                let path = std::path::Path::new(page["image_path"].as_str()?);
                let check = answer_vision::localized_print::Recheck::open(engine, path).ok()?;
                Some(check.marked_reading_margins())
            })
        {
            tasks.push(extra);
            recovered_margin = true;
        }
        if pointed || clarifying || recovered_margin || corrected_margin {
            target = named_targets(&tasks)?;
            if target.is_empty() && clarifying {
                target = "题号待确认".into();
            }
            sources.extend(associate(&selected(&tasks)));
        }
        let before = selected(&tasks);
        gap::complete_option_banks(&mut tasks, catalog, &q["id"]);
        spilled.extend(&selected(&tasks) - &before);
        sources.extend(pointer_source);
        if makeup {
            tasks = remaining::subtract(tasks, prev, catalog)?;
        }
        if !makeup
            && !late
            && !batch(scope)
            && !truthy(resend)
            && !clarifying
            && points.is_empty()
            && is_objective(kind)
            && !truthy(&read["find_wrong"])
            && !truthy(&read["explain"])
            && !truthy(&read["asks_meaning"])
        {
            let mut coverage = v["coverage"].take();
            let found = later::left_out(q, &mut tasks, &mut coverage, &spilled, &words, |prompt| {
                messages.push(json!({"role":"assistant","content":initial}));
                messages.push(json!({"role":"user","content":prompt}));
                chat(&messages, 180, Some("later_pages"))
            })?;
            if found {
                v["context_missing"] = false.into();
            }
            v["coverage"] = coverage;
        }
        if late {
            tasks = found::keep(q, tasks)?;
            target = tasks.iter().map(|t| s(&t["targets"])).collect::<Vec<_>>().join(",");
        }
        let mut recovered = false;
        for task in &mut tasks {
            recovered |= recover_split_questions(q, task);
        }
        let pages_complete = recovered
            && tasks
                .iter()
                .all(|t| s(&t["focus"]).contains("【无需补题目页】"));
        let kind = tasks.first().map_or(kind, |t| s(&t["type"]));
        let missing = !is_writing(kind)
            && kind != "客观题方法"
            && !(clarifying && tasks.iter().all(|t| truthy(&t["clarify_photo_number"])))
            && !pages_complete
            && context_missing(q, truthy(&v["context_missing"]));
        let needs = makeup
            || corrected_margin
            || recovered_margin
            || pointed
            || clarifying
            || matches!(q["intent"]["category"].as_u64(), Some(1..=6))
            || v.get("needs_answer").is_none_or(truthy);
        let needs = needs && !(late && tasks.is_empty());
        let reason = if makeup {
            "接着补讲原单尚未交付的题".to_owned()
        } else if corrected_margin {
            "按原图阅读题号旁的订正笔迹补齐漏掉的讲解目标".to_owned()
        } else if recovered_margin {
            "按学生所问数量和各页题号旁的笔迹补齐阅读任务".to_owned()
        } else if clarifying {
            "照片上有多道题，请学生补充所指题号".to_owned()
        } else if review_ungraded_batch {
            "学生未点题号，没判出错题，按整批讲".to_owned()
        } else {
            field(&v["reason"], "")
        };
        let mut context = if makeup { prev.clone() } else { json!({}) };
        context["scope"] = scope.into();
        if !makeup {
            context["source_question_ids"] = json!(sources);
        }
        context["coverage"] = v.get("coverage").cloned().unwrap_or_else(|| json!([]));
        Ok(
            json!({"needs_answer":needs,"type":kind,"targets":target,"reason":reason,
            "context_missing":missing,"tasks":tasks,"context_plan":context}),
        )
    }
}

#[cfg(test)]
mod requested_plan_tests {
    use super::*;

    #[test]
    fn fs_ticket_022_requested_material_keeps_original_writing_skill_and_targets() {
        let mut binding = json!({"source_question_id":1,"student_requests":[{"text":"老师请讲这些词怎么用作续写的作文素材"}],
            "materials":[{"id":20,"text":"retain"},{"id":21,"text":"remain"}],"invitation":"把词发给我。"});
        let mistaken = json!({"type":"阅读理解","tasks":[{"type":"阅读理解","targets":"31","focus":"讲词义","images":[4]}]});
        for (goal, expected) in [
            ("老师请讲这些词怎么用作续写的作文素材", "读后续写"),
            ("我想用这些词写求职邮件，怎样才礼貌", "应用文"),
            ("请结合原文阅读理解说说词义", "阅读理解"),
        ] {
            binding["student_requests"][0]["text"] = goal.into();
            let plan = requested_plan(&binding, &mistaken);
            let task = &plan["tasks"][0];
            assert_eq!(task["type"], expected);
            assert_eq!(plan["type"], expected);
            assert!(s(&task["focus"]).contains(goal));
            assert_eq!(task["targets"], "retain、remain");
            assert_eq!(task["images"], json!([]));
            assert_eq!(task["request_ids"], json!([20,21]));
            assert_eq!(plan["context_plan"]["source_question_ids"], json!([1]));
        }
        binding["student_requests"][0]["text"] = "请解释阅读理解里的这两个词，并给续写素材".into();
        let mixed = json!({"type":"阅读理解","tasks":[{"type":"阅读理解","targets":"retain","focus":"讲词义"},
            {"type":"读后续写","targets":"remain","focus":"作文素材"}]});
        let plan = requested_plan(&binding, &mixed);
        assert_eq!(plan["tasks"][0]["type"], "阅读理解");
        assert_eq!(plan["tasks"][0]["targets"], "retain");
        assert_eq!(plan["tasks"][1]["type"], "读后续写");
        assert_eq!(plan["tasks"][1]["targets"], "remain");
    }
}

#[cfg(test)]
mod task_scope_tests {
    use super::*;

    #[test]
    fn fs_ticket_069_only_identical_reading_tasks_are_deduplicated() {
        let first = json!({"type":"阅读理解", "material":"B篇", "targets":"25",
            "images":[1], "focus":"比较选项", "request_ids":[80]});
        let mut other_image = first.clone();
        other_image["images"] = json!([2]);
        let mut other_focus = first.clone();
        other_focus["focus"] = "讲定位方法".into();
        let mut other_request = first.clone();
        other_request["request_ids"] = json!([81]);
        let mut other_passage = first.clone();
        other_passage["material"] = "C篇".into();
        let essay = json!({"type":"应用文", "targets":"全部", "images":[3]});
        let cloze = json!({"type":"完形填空", "targets":"25", "images":[1]});
        let mut tasks = vec![
            first.clone(),
            other_image.clone(),
            first.clone(),
            other_focus.clone(),
            other_request.clone(),
            other_passage.clone(),
            essay.clone(),
            essay.clone(),
            cloze.clone(),
            cloze.clone(),
        ];
        deduplicate_reading_tasks(&mut tasks);
        assert_eq!(
            tasks,
            vec![
                first,
                other_image,
                other_focus,
                other_request,
                other_passage,
                essay.clone(),
                essay,
                cloze.clone(),
                cloze,
            ]
        );
    }

    #[test]
    fn fs_ticket_070_text_followup_inherits_kind_from_the_same_photo() {
        let q = json!({
            "parts":[{"kind":"text","text":"第25题为什么？"}],
            "image_catalog":[
                {"image_number":1,"id":100},
                {"image_number":2,"id":200},
                {"image_number":3,"id":300}
            ],
            "history":[
                {"plan":json!([{"type":"阅读理解","targets":"25","images":[2]}]).to_string(),
                 "context_plan":json!({"catalog_ids":[99,100]}).to_string()},
                {"plan":json!([{"type":"完形填空","targets":"25","images":[1]}]).to_string(),
                 "context_plan":json!({"catalog_ids":[200]}).to_string()},
                {"kind":"七选五","targets":"25"}
            ]
        });
        let mut tasks = [
            json!({"type":"其他英语问题","targets":"25","images":[1]}),
            json!({"type":"其他英语问题","targets":"25","images":[2]}),
            json!({"type":"阅读理解","targets":"25","images":[3]}),
            json!({"type":"其他英语问题","targets":"25","images":[]}),
            json!({"type":"应用文","targets":"25","images":[1]})
        ];
        prior_tasks(&q, &mut tasks).unwrap();
        assert_eq!(
            tasks.iter().map(|t| s(&t["type"])).collect::<Vec<_>>(),
            ["阅读理解", "完形填空", "阅读理解", "七选五", "应用文"]
        );
    }
}
