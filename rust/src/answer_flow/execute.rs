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
        ("原图", truthy(&q["missing_originals"])),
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
