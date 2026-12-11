use super::*;
use crate::materials::page_grade;
use crate::worker::marking::{asked_answer, asked_mark, writing_page};

static WITHDRAWN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:不用|不必|不需要|不要|别)(?:再)?(?:讲|看|解释|分析)|(?:我|已经|已)(?:都)?(?:懂|明白)了").unwrap()
});
fn item_number(item: &Value) -> Option<u32> {
    item["number"]
        .as_str()
        .and_then(|s| s.trim().parse().ok())
        .or_else(|| u32::try_from(item["number"].as_u64()?).ok())
        .filter(|n| *n > 0)
}

struct Answer<'a> {
    page: &'a Value,
    kind: &'a str,
    item: &'a Value,
    number: u32,
}

fn unique_answer<'a>(q: &'a Value, token: &str) -> Option<Answer<'a>> {
    let compact = |s: &str| {
        s.split_whitespace()
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let wanted = compact(token);
    let mut found = None;
    for page in items(&q["image_catalog"])
        .iter()
        .filter(|p| p["question_id"] == q["id"])
    {
        let Some(record) = page_grade(q, page) else {
            continue;
        };
        for m in items(&record["materials"]) {
            for item in items(&m["items"]) {
                let Some(number) = item_number(item) else {
                    continue;
                };
                if compact(s(&item["correction"])) == wanted
                    || compact(s(&item["student"])) == wanted
                {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(Answer {
                        page,
                        kind: s(&m["type"]),
                        item,
                        number,
                    });
                }
            }
        }
    }
    found
}

fn group_kind<'a>(q: &'a Value, group: &Group<'_>) -> &'a str {
    let requested = route("其他英语问题", group.words, None);
    if is_writing(requested) {
        return requested;
    }
    for page in &group.pages {
        if let Some(kind) = page_grade(q, page)
            .into_iter()
            .flat_map(|r| items(&r["materials"]))
            .map(|m| s(&m["type"]))
            .find(|kind| is_objective(kind))
        {
            return kind;
        }
    }
    let prints = printed(group);
    if let Some(kind) = prints.values().flatten().next() {
        return kind;
    }
    for page in &group.pages {
        for kind in ["完形填空", "语法填空", "阅读理解", "七选五", "听力"] {
            if s(&page["text"]).contains(kind) {
                return kind;
            }
        }
    }
    requested
}

fn writing_group(group: &Group<'_>) -> bool {
    group.pages.iter().any(|page| writing_page(page))
        || is_writing(route("其他英语问题", group.words, None))
}
fn writing_task(task: &Value) -> bool {
    is_writing(s(&task["type"]))
}

/// Finalize both initial planning and re-planning from cleaned images.
/// Return newly recovered photo groups so the worker can record the omissions.
pub(crate) fn bind(q: &Value, plan: &mut Value) -> Vec<String> {
    if q["context_plan"]["remaining_makeup"] == true
        || q["intent"]["requested_material"]["source_question_id"].is_i64()
    {
        return vec![];
    }
    let mut groups = photo_groups(q);
    groups.retain(|g| {
        !WITHDRAWN.is_match(g.words)
            && (g.ink.is_some()
                || !g.numbers.is_empty()
                || asked_mark(g.words).is_some()
                || asked_answer(g.words).is_some()
                || crate::intake_text::explicit_request(g.words, None)
                || ["讲讲", "讲下", "讲一讲", "看看这", "请分析", "帮我分析"]
                    .iter()
                    .any(|p| g.words.contains(p))
                || crate::local_intent::direct_question(g.words))
    });
    let mut answers = BTreeMap::new();
    // A question can precede the photo as well. A unique match supplies its page.
    for p in items(&q["parts"]) {
        let words = s(p.get("student_text").unwrap_or(&p["text"]));
        if p["kind"] != "text"
            || p["role"] != "student"
            || !p["question_id"].is_null() && p["question_id"] != q["id"]
            || p["student_text"].as_str().is_none()
                && (truthy(&p["quoted"]) || truthy(&p["quote"]) && p["quote"] != "{}")
            || WITHDRAWN.is_match(words)
            || quoted_text(words).unwrap_or(true)
        {
            continue;
        }
        let Some(id) = p["id"].as_i64() else { continue };
        if named(words).is_ok_and(|ns| ns.is_empty())
            && let Some(word) = asked_answer(words)
            && let Some(answer) = unique_answer(q, word)
        {
            if let Some(g) = groups.iter_mut().find(|g| g.id == id) {
                if writing_group(g) { continue; }
                if !g.pages.iter().any(|p| p["id"] == answer.page["id"]) {
                    g.pages = vec![answer.page];
                }
            } else {
                groups.push(Group {
                    id,
                    words,
                    pages: vec![answer.page],
                    ink: None,
                    numbers: BTreeSet::new(),
                });
            }
            answers.insert(id, (word, answer));
        }
    }
    let mut tasks = items(&plan["tasks"]).to_vec();
    let mut warnings = Vec::new();
    let mut changed = false;
    for group in &groups {
        if writing_group(group) { continue; }
        let pages = images(&group.pages);
        let mark = asked_mark(group.words).filter(|_| group.numbers.is_empty());
        let answer = answers.get(&group.id);
        if mark.is_none() && answer.is_none() {
            continue;
        }
        let inferred = answer
            .map(|(_, a)| a.kind)
            .filter(|s| is_objective(s))
            .unwrap_or_else(|| group_kind(q, group));
        let owner = tasks
            .iter()
            .position(|t| !writing_task(t) && items(&t["request_ids"]).contains(&json!(group.id)))
            .or_else(|| {
                tasks.iter().position(|t| {
                    let selected = task_images(t);
                    !writing_task(t) && items(&t["request_ids"]).is_empty()
                        && !selected.is_empty()
                        && selected.is_subset(&pages)
                        && (t["type"] == inferred || !is_objective(inferred))
                })
            })
            .or_else(|| {
                tasks.iter().position(|t| {
                    let selected = task_images(t);
                    !writing_task(t) && items(&t["request_ids"]).is_empty()
                        && t["type"] == inferred
                        && (selected.is_empty() || !selected.is_disjoint(&pages))
                })
            })
            .or_else(|| {
                (tasks.len() == 1
                    && groups.len() == 1
                    && !writing_task(&tasks[0])
                    && items(&tasks[0]["request_ids"]).is_empty()
                    && (task_images(&tasks[0]).is_empty()
                        || !task_images(&tasks[0]).is_disjoint(&pages)))
                .then_some(0)
            });
        let kind = if inferred == "其他英语问题" {
            owner.map(|i| s(&tasks[i]["type"])).unwrap_or(inferred)
        } else {
            inferred
        }
        .to_owned();
        let index = owner.unwrap_or_else(|| {
            tasks.push(json!({"type":kind,"material":"","images":pages,"targets":"全部","focus":group.words}));
            warnings.push(format!("规划漏掉消息 #{} 对应的图 {:?}，已补入讲解任务", group.id, pages));
            tasks.len()-1
        });
        let task = &mut tasks[index];
        let located = group.ink.is_some()
            && items(&task["request_ids"]).contains(&json!(group.id))
            && named(s(&task["targets"])).is_ok_and(|ns| !ns.is_empty());
        task["images"] = json!(pages);
        task["request_ids"] = json!([group.id]);
        if let Some((word, a)) = answer {
            let unit = if a.kind == "语法填空" {
                "空"
            } else {
                "题"
            };
            let red = s(&a.item["correction"]).trim();
            let source = if red.is_empty() {
                format!("卷面学生原答案为 {}", s(&a.item["student"]))
            } else {
                format!("卷面红笔订正为 {red}")
            };
            task["type"] = kind.into();
            task["targets"] = a.number.to_string().into();
            task["focus"] = format!(
                "学生问的是第 {} {unit}为什么是 {word}（{source}）",
                a.number
            )
            .into();
            task["asked_answer_evidence"] =
                json!({"question":task["focus"],"before":a.item["before"],"after":a.item["after"]});
            task.as_object_mut().unwrap().remove("clarify_photo_number");
        } else if let Some(style) = mark {
            let ns: BTreeSet<_> = group
                .pages
                .iter()
                .filter_map(|page| page_grade(q, page))
                .flat_map(|r| items(&r["student_marks"]))
                .filter(|m| {
                    matches!(s(&m["style"]), "划线" | "圈出" | "打点" | "星标")
                        && (style == "全部" || m["style"] == style)
                })
                .filter_map(item_number)
                .collect();
            if !ns.is_empty() || (!located && !truthy(&task["clarify_photo_number"])) {
                task["type"] = kind.into();
                task["targets"] = if ns.is_empty() {
                    "全部".into()
                } else {
                    targets(&ns)
                }
                .into();
                task["focus"] = if ns.is_empty() {
                    "学生所指标记未能定位，按本组照片整篇讲解。".into()
                } else {
                    format!("{}；只讲本组标出的第 {} 题。", group.words, targets(&ns))
                }
                .into();
                task.as_object_mut().unwrap().remove("clarify_photo_number");
            }
        }
        changed = true;
    }
    // A shared model task can lose a group when narrowed to the uniquely matched blank.
    // Check coverage after all such edits, including groups without a mark or answer token.
    for group in &groups {
        if writing_group(group) { continue; }
        let pages = images(&group.pages);
        if tasks.iter().any(|t| !writing_task(t) && !task_images(t).is_disjoint(&pages)) {
            continue;
        }
        let kind = group_kind(q, group);
        if let Some(t) = tasks
            .iter_mut()
            .find(|t| !writing_task(t) && task_images(t).is_empty()
                && (t["type"] == kind || groups.len() == 1))
        {
            if groups.len() == 1 {
                continue;
            }
            t["images"] = json!(pages);
            t["request_ids"] = json!([group.id]);
        } else {
            tasks.push(json!({"type":kind,"images":pages,"targets":"全部","focus":group.words,"request_ids":[group.id]}));
            warnings.push(format!(
                "规划漏掉消息 #{} 对应的图 {:?}，已按本组整篇补任务",
                group.id, pages
            ));
        }
        changed = true;
    }
    if changed {
        for task in &mut tasks {
            if writing_task(task) { continue; }
            let selected = task_images(task);
            let others: BTreeSet<_> = groups
                .iter()
                .filter(|g| !selected.is_empty() && selected.is_disjoint(&images(&g.pages)))
                .map(|g| g.id)
                .chain(
                    items(&task["other_photo_request_ids"])
                        .iter()
                        .filter_map(Value::as_i64),
                )
                .collect();
            if !others.is_empty() {
                task["other_photo_request_ids"] = json!(others);
            }
        }
        plan["needs_answer"] = true.into();
        plan["type"] = tasks[0]["type"].clone();
        plan["targets"] = tasks
            .iter()
            .map(|t| s(&t["targets"]))
            .collect::<Vec<_>>()
            .join("；")
            .into();
        plan["tasks"] = tasks.into();
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Value {
        let mut q = json!({"id":1,"student":"甲","parts":[],"image_catalog":[],
            "grading":{"images":[]}});
        for (i, kind, ask) in [
            (1, "完形填空", "请解释我画了线的几题。"),
            (2, "语法填空", "这里为何要填 whose？"),
        ] {
            let p = json!({"id":i*2,"question_id":1,"role":"student","kind":"image",
                "image_number":i,"text":kind});
            q["image_catalog"].as_array_mut().unwrap().push(p.clone());
            q["parts"].as_array_mut().unwrap().extend([
                p,
                json!({"id":i*2+1,"question_id":1,
                "role":"student","kind":"text","text":ask}),
            ]);
            q["grading"]["images"].as_array_mut().unwrap().push(json!({"message_id":i*2,
                "image":i,"question_id":1,"status":"GRADED","materials":[{"type":kind,"items":[]}]}));
        }
        q["grading"]["images"][0]["student_marks"] = json!([
            {"number":43,"style":"划线"},{"number":44,"style":"划线"},{"number":51,"style":"划线"},
            {"number":49,"style":"打点"},{"number":48,"style":"勾"},{"number":50,"style":"订正字母"}]);
        q["grading"]["images"][1]["materials"][0]["items"] = json!([
            {"number":58,"student":"drawing","correction":"drawn"},
            {"number":"59","student":"who","correction":" Whose ","before":"a gardener","after":"seeds won prizes"}]);
        q
    }

    fn plan() -> Value {
        json!({"needs_answer":true,"type":"语法填空","targets":"58","tasks":[
            {"type":"完形填空","images":[1],"targets":"全部"},
            {"type":"语法填空","images":[2],"targets":"58","focus":"解释前一个空"}]})
    }

    #[test]
    fn fs_ticket_051_answer_token() {
        let mut q = ticket();
        q["parts"][1]["text"] = "请讲这篇完形填空".into();
        for (ask, target) in [
            ("这里为什么是 WHOSE？", "59"),
            ("这个地方为什么填 who？", "59"),
            ("为什么选 DRAWN？", "58"),
        ] {
            q["parts"][3]["text"] = ask.into();
            let mut result = plan();
            assert!(bind(&q, &mut result).is_empty());
            let task = &result["tasks"][1];
            assert_eq!(task["targets"], target);
            #[cfg(windows)]
            {
                let mut user = json!({"role":"user","content":"本次提问"});
                crate::brain::conversation::add_asked_answer(&mut user, task);
                let note = s(&user["content"]);
                assert!(
                    note.contains("卷面红笔订正为")
                        && note.contains("匹配版本原题答案")
                        && note.contains("不凭它否定订正")
                );
                if target == "59" {
                    assert!(
                        note.contains("a gardener ___ seeds won prizes")
                            && note.contains("识别文字可能缺词")
                    );
                    assert!(note.to_ascii_lowercase().contains("卷面红笔订正为 whose"));
                }
            }
        }
        let mut two = q.clone();
        two["parts"][3]["text"] = "这里为何填 whose？".into();
        two["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":9,"question_id":1,"role":"student",
            "kind":"text","text":"另外为什么是 drawn？"}));
        let mut result = plan();
        bind(&two, &mut result);
        for (id, n) in [(5, "59"), (9, "58")] {
            assert!(
                items(&result["tasks"])
                    .iter()
                    .any(|t| t["request_ids"] == json!([id]) && t["targets"] == n)
            );
        }
        q["grading"]["images"][1]["materials"][0]["items"][0]["correction"] = "w h o s e".into();
        for ask in [
            "为什么填 whose？",
            "为什么填 when？",
            "第58空为什么填 who？",
        ] {
            q["parts"][3]["text"] = ask.into();
            let mut result = plan();
            let original = result.clone();
            assert!(bind(&q, &mut result).is_empty());
            assert_eq!(result, original, "{ask}");
        }
    }

    #[test]
    fn fs_ticket_052_photo_groups() {
        let q = ticket();
        let material = crate::materials::material(&q, None, &Value::Null).unwrap();
        assert!(material.contains("【学生标出的题号】") && material.contains("图1：43（划线）"));
        assert!(asked_mark("我在文中划线的词是什么含义？").is_none());
        for (words, marks, expected) in [
            ("请帮我讲一下画了线的几道题", true, "43,44,51"),
            ("请讲我打了记号的题", true, "43,44,49,51"),
            ("请讲圈出来的题", false, "全部"),
            ("请讲一下这篇完形填空", false, "全部"),
        ] {
            let mut q = q.clone();
            q["parts"][1]["text"] = words.into();
            if !marks {
                q["grading"]["images"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("student_marks");
            }
            let mut result = plan();
            result["tasks"].as_array_mut().unwrap().remove(0);
            result["tasks"][0]["images"] = json!([1, 2]);
            let warnings = bind(&q, &mut result);
            assert_eq!(warnings.len(), 1, "{words}");
            assert!(warnings[0].contains("#3"));
            let tasks = items(&result["tasks"]);
            assert_eq!(tasks.len(), 2);
            let cloze = tasks.iter().find(|t| t["images"] == json!([1])).unwrap();
            assert_eq!(cloze["type"], "完形填空");
            assert_eq!(cloze["targets"], expected);
            assert!(
                tasks
                    .iter()
                    .any(|t| t["images"] == json!([2]) && t["targets"] == "59")
            );
        }
        for (page, words) in [
            ("应用文写作：1. 交代地点；2. 说明经过；3. 分享收获。\nDear Kim, ______", "请帮我看看这一页"),
            ("The class visited a garden.", "请帮我批改这篇作文"),
        ] {
            let mut q = ticket();
            q["parts"][0]["text"] = page.into();
            q["image_catalog"][0]["text"] = page.into();
            q["parts"][1]["text"] = words.into();
            q["parts"][3]["text"] = "请讲一下这组语法填空题".into();
            q["grading"] = Value::Null;
            for essay_images in [json!([]), json!([1]), json!([1, 2])] {
                let essay = json!({"type":"应用文","images":essay_images,"targets":"润色",
                    "focus":"检查信件结尾","writing_sources":[{"id":2,"role":"draft"}]});
                let mut result = json!({"tasks":[essay]});
                let warnings = bind(&q, &mut result);
                assert_eq!(warnings.len(), 1, "{page} {words}");
                assert!(warnings[0].contains("#5"));
                let tasks = items(&result["tasks"]);
                assert_eq!(tasks.len(), 2);
                assert_eq!(tasks[0], essay);
                assert_eq!(tasks[1]["type"], "语法填空");
                assert_eq!(tasks[1]["images"], json!([2]));
                assert_eq!(tasks[1]["targets"], "全部");
            }
            let mut result = json!({"tasks":[]});
            assert_eq!(bind(&q, &mut result).len(), 1);
            assert_eq!(items(&result["tasks"]).len(), 1);
            assert_eq!(result["tasks"][0]["request_ids"], json!([5]));
        }
    }
}
