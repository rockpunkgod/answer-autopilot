//! Execute saved worksheet plans against the same teacher used by the request builder.
use super::*;
use crate::{
    brain::{
        Transport,
        model::{self, Teacher},
    },
    config::truthy,
    cursor::{delivery, ledger},
    intake_text::question_numbers,
    local_intent::LocalModel,
    planning::is_writing,
    segments::{self, UnclearPart, WritingBlock},
    worker::writing,
};
use answer_vision::{choice_visual, writing::binding};
use rusqlite::params;
use serde_json::json;

mod draft;

pub fn photo_number_request(task: &Value) -> Option<String> {
    if task["clarify_photo_number"] != true {
        return None;
    }
    let photos = list(&task["images"])
        .iter()
        .filter_map(Value::as_u64)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join("、");
    (!photos.is_empty()).then(|| format!("图片 {photos} 里有几道题。你指的是第几题？"))
}

fn writing_delivery(body: &str) -> (String, Vec<WritingBlock>) {
    if !(body.contains(segments::ESSAY_START) || body.contains(segments::ESSAY_END)) {
        let body = segments::humanize_writing(body);
        let parts = segments::writing_blocks(&body);
        return (body, parts);
    }
    let parts = segments::writing_feedback_blocks(body);
    let body = parts
        .iter()
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    (body, parts)
}

// Each writing unit must contribute its own deliverable. A separate
// request for a clearer photo is handled at the end by reread::request.
fn append_writing(
    body: &str,
    blocks: &mut Vec<WritingBlock>,
    prefix: &str,
    max: i64,
) -> Result<(String, usize, usize)> {
    let (clean, parts) = writing_delivery(body);
    if clean.trim().is_empty() {
        return Err("EMPTY_COMPLETION".into());
    }
    let start = segments::freeze_messages(blocks, prefix, max)?.len();
    blocks.extend(parts);
    let end = segments::freeze_messages(blocks, prefix, max)?.len();
    if end <= start {
        return Err("EMPTY_COMPLETION".into());
    }
    Ok((clean, start, end))
}

/// Tells a method task which questions the other tasks of the ticket explain.
fn name_questions_elsewhere(tasks: &mut [Value]) {
    let numbers = tasks
        .iter()
        .filter(|t| crate::planning::is_objective(s(t, "type")) && photo_number_request(t).is_none())
        .filter_map(|t| question_numbers(s(t, "targets")).ok())
        .flatten()
        .collect::<BTreeSet<_>>();
    if numbers.is_empty() {
        return;
    }
    let numbers = numbers.iter().map(ToString::to_string).collect::<Vec<_>>().join("、");
    for t in tasks.iter_mut().filter(|t| t["type"] == "客观题方法") {
        t["_elsewhere"] = numbers.as_str().into();
    }
}

fn current(ctx: &Review) -> Result<bool> {
    ctx.db.query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE id=? AND updated_at IS ? AND status='ANSWERING')",
        params![ctx.row["id"].as_i64(),ctx.row["updated_at"].as_f64()], |r|r.get(0))
        .map_err(|e|e.to_string())
}

pub fn run<T: Transport>(
    ctx: &Review,
    teacher: &mut Teacher<T>,
    local: &impl LocalModel,
    q: &mut Value,
    tasks: Vec<Value>,
    missing: &str,
) -> Result<Option<(String, String)>> {
    let mut tasks = tasks;
    for task in &mut tasks {
        let wanted = question_numbers(s(task, "targets")).map_err(|e| e.to_string())?;
        choice_visual::scope_reading_pages(list(&q["image_catalog"]), task, &wanted);
    }
    keys::bind_task_evidence(q, &tasks);
    let photos = writing::current_photos(q)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let sheet_note = binding::separate_prompt_sheet(q, &mut tasks, &writing::words(q), &photos);
    if tasks.iter().filter(|t| is_writing(s(t, "type"))).count() > 1 {
        let draft_ids: Vec<_> = list(&q["image_catalog"]).iter()
            .filter(|page| tasks.iter().any(|task| crate::brain::turns::draft_page(task, page)))
            .filter_map(|page| page["id"].as_i64())
            .collect();
        q["batch_draft_ids"] = json!(draft_ids);
    }
    let lost = lost_pages(ctx, q, &tasks)?;
    if !lost.is_empty() {
        ctx.event("WARN", &format!(
            "本单第 {} 张照片只取到缩略图，没找到原图，上面的题这次讲不了。程序会继续找，讲解发完后 24 小时内找到就自动补讲",
            lost.join("、")
        ))?;
    }
    name_questions_elsewhere(&mut tasks);
    let total = tasks.len();
    let mut bodies = Vec::new();
    let mut summaries = Vec::new();
    let mut blocks = Vec::<WritingBlock>::new();
    let mut unclear = Vec::<UnclearPart>::new();
    let mut checks = Vec::new();
    let mut asking_photo_number = false;
    let max = ctx.cfg.values["max_message_chars"].as_i64().unwrap_or(500);
    let prefix = delivery::prefix(
        ctx.cfg.values["reply_prefix"].as_str().unwrap_or_default(),
        s(ctx.row, "student"),
    )
    .map_err(|e| e.to_string())?;
    for (i, t) in tasks.iter_mut().enumerate() {
        let part = Review {
            cfg: ctx.cfg,
            db: ctx.db,
            row: ctx.row,
            index: i + 1,
            total,
        };
        if !current(ctx)? {
            return Ok(None);
        }
        if let Some(question) = photo_number_request(t) {
            asking_photo_number = true;
            blocks.push((false, question.clone()));
            bodies.push(question);
            continue;
        }
        t["_multipart"] = (total > 1).into();
        part.activity(&format!(
            "正在作答第 {}/{} 个任务，{} {}",
            i + 1,
            total,
            s(t, "type"),
            s(t, "targets")
        ))?;
        let draft = draft::one(&part, teacher, local, q, t)?;
        if !current(ctx)? {
            return Ok(None);
        }
        let has_unclear = draft.unclear.is_some();
        let checked = !has_unclear && !truthy(&draft.check["review"]);
        let mut deliverable = false;
        let body = draft.body;
        let summary = draft.summary;
        if let Some(reason) = draft.unclear {
            unclear.push(reason);
        }
        checks.push(draft.check);
        if is_writing(s(t, "type")) && (!has_unclear || !body.is_empty()) {
            let (body, start, end) = append_writing(&body, &mut blocks, &prefix, max)?;
            bodies.push(body);
            if truthy(&t["unit"]) {
                deliverable = true;
                if let Some(units) = q["context_plan"]["writing_units"].as_array_mut() {
                    for u in units.iter_mut().filter(|u| {
                        u["origin"] == t["unit"]["origin"] && u["unit"] == t["unit"]["unit"]
                    }) {
                        u["delivery_start"] = start.into();
                        u["delivery_end"] = end.into();
                    }
                }
            }
        } else if !body.is_empty() {
            blocks.push((false, body.clone()));
            bodies.push(body);
        }
        // A model reply can become empty after the delivery cleanup, or
        // fail to freeze. Do not reuse it until the whole unit is usable.
        teacher.transport.writing_checked(checked && deliverable);
        if !summary.is_empty() {
            let label = s(t, "material");
            summaries.push(if total > 1 && !label.is_empty() && meaningful(&summary) {
                format!("【{label}】{summary}")
            } else {
                summary
            });
        }
    }
    if !current(ctx)? {
        return Ok(None);
    }
    if bodies.is_empty() && truthy(&q["context_plan"]["writing_units"]) {
        return Err("作文单元尚未生成".into());
    }
    let request = reread::request(ctx, teacher, &unclear)?;
    for note in [sheet_note.as_str(), missing, &request]
        .into_iter()
        .filter(|s| !s.is_empty())
    {
        bodies.push(note.into());
        blocks.push((false, note.into()));
    }
    let tries = ctx.row["attempts"].as_i64().unwrap_or_default();
    // The page may have come with an earlier ticket: the student asks again for what was left out.
    let unread = !lost.is_empty()
        || tasks.iter().any(|t| {
            crate::brain::turns::selected(q, t)
                .iter()
                .any(|p| crate::originals::only_tile(p))
        });
    if all_undecided(&bodies, &summaries, unread, tries) {
        bodies.push(UNDECIDED.into());
        blocks.push((false, UNDECIDED.into()));
    }
    if blocks.iter().any(|b| b.0) || truthy(&q["context_plan"]["writing_units"]) {
        q["_answer_messages"] = json!(segments::freeze_messages(&blocks, &prefix, max)?);
    }
    q["_task_checks"] = checks.into();
    let mut summary = summaries
        .iter()
        .filter(|s| meaningful(s))
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("；");
    if summary.is_empty() && !summaries.is_empty() {
        summary = "无".into();
    }
    let gaps = [
        ("原图", truthy(&q["missing_originals"]) || !lost.is_empty()),
        ("作文材料", !missing.is_empty()),
        ("看不清", !request.is_empty()),
        ("待定", summary.contains("待定")),
        ("题面", truthy(&q["context_plan"]["question_text_missing"])),
        ("题号", asking_photo_number),
    ]
    .into_iter()
    .filter_map(|(n, b)| b.then_some(n))
    .collect::<Vec<_>>();
    let tx = ctx.db.unchecked_transaction().map_err(|e| e.to_string())?;
    let owns:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE id=? AND status='ANSWERING' AND updated_at IS ?)",
        params![ctx.row["id"].as_i64(),ctx.row["updated_at"].as_f64()],|r|r.get(0)).map_err(|e|e.to_string())?;
    if !owns {
        return Ok(None);
    }
    let key = format!("incomplete:{}", ctx.row["id"]);
    if gaps.is_empty() {
        tx.execute("DELETE FROM kv WHERE key=?", [key])
            .map_err(|e| e.to_string())?;
    } else {
        ledger::put(
            &tx,
            &key,
            &json!({"at":chrono::Utc::now().timestamp_millis() as f64/1000.,"gaps":gaps}),
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    if bodies.is_empty() {
        return Err("EMPTY_COMPLETION".into());
    }
    Ok(Some((bodies.join("\n\n"), summary)))
}

const UNDECIDED: &str = "这道题我还不能确定答案。";

/// Nothing asked for could be read, and the student is not to blame for it: one sentence goes
/// out. An empty reply would be asked for again, and paid for again, for an hour. With every
/// page in hand that is worth trying twice.
fn all_undecided(bodies: &[String], summaries: &[String], unread: bool, tries: i64) -> bool {
    let open = summaries.iter().any(|s| s.contains("待定"));
    // One draft in ten leaves the summary out.
    let silent = !summaries.iter().any(|s| meaningful(s));
    bodies.is_empty() && (open && (unread || tries >= 2) || unread && silent)
}

/// Which of the ticket's photos, counted as the student sent them, were not read for want of
/// their original. After 补收照片 the new file stands for the tile.
fn lost_pages(ctx: &Review, q: &Value, tasks: &[Value]) -> Result<Vec<String>> {
    let lost = crate::originals::lost_pages(q, tasks);
    if lost.is_empty()
        || ctx.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages m JOIN kv k ON k.key='cache_photo_part:'||m.id WHERE m.question_id=?)",
            [ctx.row["id"].as_i64()],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    {
        return Ok(vec![]);
    }
    let own = list(&q["image_catalog"])
        .iter()
        .filter(|p| p["question_id"] == q["id"])
        .map(|p| &p["id"])
        .collect::<Vec<_>>();
    Ok(lost
        .iter()
        .filter_map(|p| own.iter().position(|id| **id == p["id"]))
        .map(|i| (i + 1).to_string())
        .collect())
}

fn meaningful(summary: &str) -> bool {
    !matches!(summary.trim_matches([' ', '.', '。']), "" | "无" | "無")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_086_each_essay_needs_a_visible_body_after_cleanup() {
        let mut blocks = vec![];
        let (_, first, end) = append_writing("开头很好。", &mut blocks, "＠同学 ", 500).unwrap();
        assert_eq!((first, end), (0, 1));
        for reply in ["【汇总】无", "  ", "印刷首句到 the gate 为止，手写从 Tom waved 开始。"] {
            let body = segments::split_summary(reply).0;
            assert_eq!(
                append_writing(body, &mut blocks, "＠同学 ", 500).unwrap_err(),
                "EMPTY_COMPLETION"
            );
            assert_eq!(blocks.len(), 1);
        }
        let (_, next, end) = append_writing(
            "第二篇开头自然。\n【范文开始】Dear Pat,\nThank you.【范文结束】",
            &mut blocks,
            "＠同学 ",
            500,
        )
        .unwrap();
        assert_eq!((next, end), (1, 3));
        let frozen = segments::freeze_messages(&blocks, "＠同学 ", 500).unwrap();
        assert_eq!(frozen[2], "Dear Pat,\nThank you.");
    }

    #[test]
    fn fs_delivery_010_plain_writing_feedback_uses_cleaned_body_and_preserves_sample() {
        let boundary = "印刷首句到 the gate 为止，手写从 Tom waved 开始。";
        let plain = format!("先看结构。{boundary}\n\n结尾很好。");
        let (body, blocks) = writing_delivery(&plain);
        assert_eq!(body, "先看结构。\n\n结尾很好。");
        assert_eq!(
            segments::freeze_messages(&blocks, "", 500).unwrap(),
            ["先看结构。", "结尾很好。"]
        );
        let sample = format!("{boundary}\n【范文开始】Dear Amy,\n{boundary}\nLi Hua【范文结束】\n结尾很好。");
        let (body, blocks) = writing_delivery(&sample);
        assert_eq!(body, format!("Dear Amy,\n{boundary}\nLi Hua\n\n结尾很好。"));
        assert_eq!(
            segments::freeze_messages(&blocks, "", 500).unwrap(),
            [format!("Dear Amy,\n{boundary}\nLi Hua"), "结尾很好。".into()]
        );
        let multiline = format!("请看这个示例：“前面一句。\n{boundary}\n后面一句。”\n【范文开始】Dear Amy,\nLi Hua【范文结束】");
        let (body, blocks) = writing_delivery(&multiline);
        assert!(body.contains(boundary));
        assert_eq!(blocks[1], (false, boundary.to_owned()));
        assert_eq!(blocks[3], (true, "Dear Amy,\nLi Hua".into()));
    }
}

/// Ticket 881: a student asked about question 24 and, separately, how to find the main idea
/// of a paragraph. The answer to the second part explained question 24 all over again.
#[test]
fn fs_ticket_120_a_method_answer_leaves_the_questions_to_their_own_part() {
    let mut tasks = vec![
        json!({"type":"阅读理解","targets":"24,26","images":[1],"focus":"词义"}),
        json!({"type":"客观题方法","targets":"全部","images":[1],"focus":"怎样概括段落大意"}),
        json!({"type":"应用文","targets":"66","images":[2]}),
        json!({"type":"七选五","targets":"36","images":[2],"clarify_photo_number":true}),
    ];
    name_questions_elsewhere(&mut tasks);
    let prompt = |task: &Value, index: usize, total: usize| {
        let mut out = String::new();
        crate::brain::turns::instructions(&mut out, &json!({"parts":[{"kind":"image"}]}), task, s(task, "type"), s(task, "targets"), index, total, false);
        out
    };
    let method = prompt(&tasks[1], 2, 2);
    assert!(method.contains("第 24、26 题由同一条回复的其他部分讲") && method.contains("不要再称呼同学"), "{method}");
    assert!(!method.contains("若学生还明确要求做题"));
    assert!(tasks[0].get("_elsewhere").is_none());
    // Alone, or beside another method question, it still works the questions it is asked to.
    let mut alone = vec![tasks[1].clone(), tasks[1].clone()];
    for t in &mut alone { t.as_object_mut().unwrap().remove("_elsewhere"); }
    name_questions_elsewhere(&mut alone);
    let method = prompt(&alone[0], 1, 1);
    assert!(method.contains("若学生还明确要求做题") && !method.contains("不要再称呼同学"));
}

/// Ticket 903 asked about a page of which only the chat's tile was found. With nothing else in
/// the ticket the answer would have no body at all.
#[test]
#[cfg(feature = "native-ocr")]
fn fs_ticket_123_a_ticket_of_one_unread_page_gets_a_sentence_and_one_reminder() {
    let all = |bodies: &[&str], summary: &str, lost, tries| {
        let own = |words: &[&str]| words.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        all_undecided(&own(bodies), &own(&[summary]), lost, tries)
    };
    assert!(all(&[], "29 待定，31 待定", true, 0));
    // With every page in hand the model is asked again first.
    assert!(!all(&[], "29 待定", false, 1) && all(&[], "29 待定", false, 2));
    assert!(!all(&["第 23 题讲解"], "23 A，29 待定", true, 0) && !all(&[], "23 A", true, 5));
    // The model may say nothing at all about the page.
    assert!(all(&[], "", true, 0) && all(&[], "无", true, 0) && !all(&[], "", false, 5));

    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, w, h| {
        let path = dir.path().join(name);
        image::RgbImage::new(w, h).save(&path).unwrap();
        path
    };
    let page = |id: i64, ticket: i64, path: &std::path::Path, text: &str| json!({"id":id,"image_number":id-70,"question_id":ticket,"kind":"image","image_path":path,"text":text});
    let (tile, full) = (file("tile.png", 197, 290), file("page.png", 1112, 1632));
    // The reminder counts the ticket's own photos, not those of earlier tickets.
    let q = json!({"id":9,"image_catalog":[page(71, 8, &tile, ""), page(72, 9, &full, ""),
        page(73, 9, &tile, ""), page(74, 9, &tile, "")]});
    let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let cfg = crate::config::Settings::load(dir.path());
    let row = json!({"id":9,"group_name":"合成群"});
    let ctx = Review { cfg: &cfg, db: store.connection(), row: &row, index: 1, total: 1 };
    assert_eq!(lost_pages(&ctx, &q, &[]).unwrap(), ["2", "3"]);
    // The new file of 补收照片 stands for the tile.
    store.connection().execute("INSERT INTO messages(id,question_id,group_name,side,kind,role,seen_at) VALUES(80,9,'合成群','left','image','student','2026-01-15T09:00:00+09:00')", []).unwrap();
    store.put("cache_photo_part:80", &json!(true)).unwrap();
    assert!(lost_pages(&ctx, &q, &[]).unwrap().is_empty());
}
