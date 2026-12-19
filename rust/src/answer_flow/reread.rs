//! Consult the original again before asking a student to photograph a specific missing passage.
use super::*;
use crate::{
    brain::{Transport, blanks, model::Teacher},
    config::truthy,
    segments::{self, UnclearPart},
};
use answer_vision::{
    recover::{self, Recovery},
    writing::{content, genre},
};
use serde_json::json;
use std::{collections::HashMap, path::PathBuf};
pub(super) fn add_to(task: &mut Value, key: &str, extra: &Value) {
    if !task[key].is_object() {
        task[key] = json!({});
    }
    if let Some(map) = extra.as_object() {
        task[key].as_object_mut().unwrap().extend(map.clone());
    }
}
pub fn items<T: Transport>(
    teacher: &mut Teacher<T>,
    pages: &[Value],
    numbers: &[String],
    task: &Value,
    shared: bool,
) -> Result<Value> {
    let ask = teacher.figure_reader.ok_or("未开启图片复读服务")?;
    let paths = pages
        .iter()
        .map(|p| PathBuf::from(s(p, "image_path")))
        .collect::<Vec<_>>();
    recover::read_items(
        teacher.ocr,
        &paths,
        numbers,
        s(task, "material"),
        shared,
        ask,
    )
    .map_err(|e| e.to_string())
}
/// The questions to ask a clearer photo for, and the ones left open without a word. What another
/// photo cuts off may be on a page of the task of which only the tile was found, and the print
/// missing from an answer sheet on any such page of the ticket.
pub(crate) fn resend(
    unknown: Vec<String>,
    hidden: &Value,
    tile: bool,
    lost: bool,
) -> (Vec<String>, Vec<String>) {
    unknown.into_iter().partition(|n| {
        hidden[n].as_str().is_some_and(|why| {
            !(tile && why.ends_with("没拍全") || lost && why == "只有答题卡")
        })
    })
}
pub fn unclear<T: Transport>(
    ctx: &Review,
    teacher: &mut Teacher<T>,
    q: &Value,
    t: &mut Value,
    mut answer: String,
    mut unknown: Vec<String>,
) -> Result<(String, Option<UnclearPart>)> {
    let sheet = super::options::worksheet(q, t);
    let unit = if sheet || t["type"] == "阅读理解" {
        "题"
    } else {
        "空"
    };
    let source = if unit == "题" {
        "题干和选项"
    } else {
        "原句"
    };
    let target = unknown.join("、");
    if teacher.figure_reader.is_none()
        || crate::planning::is_writing(s(t, "type"))
        || !truthy(&ctx.cfg.values["u2_enabled"])
        || list(&q["image_catalog"]).is_empty()
    {
        ctx.event(
            "WARN",
            &format!(
                "识别缺口：第 {target} {unit}从文字定不了{source}，看图复核未开启，不向学生要清晰版"
            ),
        )?;
        return Ok((answer, None));
    }
    let selected = set(&t["images"]);
    let mut pages = list(&q["image_catalog"])
        .iter()
        .filter(|p| {
            selected.is_empty()
                || p["image_number"]
                    .as_i64()
                    .is_some_and(|n| selected.contains(&n))
        })
        .cloned()
        .collect::<Vec<_>>();
    let listed = selected.is_subset(
        &pages
            .iter()
            .filter_map(|p| p["image_number"].as_i64())
            .collect(),
    );
    // What cannot be read on a tile may be perfectly clear on the student's photo: whether the
    // print is hidden is judged on the other photos, and on tiles alone not at all.
    let tile = pages.iter().any(crate::originals::only_tile);
    let lost = tile || !crate::originals::lost_pages(q, std::slice::from_ref(t)).is_empty();
    let tiles_only = pages.iter().all(crate::originals::no_original);
    if !tiles_only {
        pages.retain(|p| !crate::originals::no_original(p));
    }
    let mut paths = pages
        .iter()
        .map(|p| PathBuf::from(s(p, "image_path")))
        .collect::<Vec<_>>();
    if !listed {
        paths.push(PathBuf::new());
    }
    ctx.activity(&format!("看图复核第 {target} {unit}的{source}"))?;
    let mut read = || -> Result<(Value, Value, Value)> {
        let mut data = json!({});
        let mut todo = unknown.clone();
        if sheet {
            data = items(teacher, &pages, &unknown, t, false)?;
            add_to(t, "items", &data);
            todo.retain(|n| data.get(n).is_none());
        }
        if todo.is_empty() {
            return Ok((data, json!({}), json!({})));
        }
        let ask = teacher.figure_reader.ok_or("未开启图片复读服务")?;
        let thumbs = ctx.cfg.home.join("thumbs");
        let job = Recovery {
            paths: &paths,
            numbers: &todo,
            material: s(t, "material"),
            unit,
            full_page_only: sheet,
            pages: &pages,
            thumbs_dir: &thumbs,
            verified: teacher.verified,
            transcripts: &blanks::SHEETS,
        };
        let (readings, hidden) =
            recover::recover_blanks(teacher.ocr, &job, ask).map_err(|e| e.to_string())?;
        Ok((data, readings, hidden))
    };
    let (data, readings, hidden) = match read() {
        Ok((data, readings, _)) if tiles_only => (data, readings, json!({})),
        Ok(v) => v,
        Err(e) => {
            ctx.event(
                "WARN",
                &format!("识别缺口：第 {target} {unit}看图复核失败（{e}），不向学生要清晰版"),
            )?;
            return Ok((answer, None));
        }
    };
    if truthy(&data) || truthy(&readings) {
        let nums = [&data, &readings]
            .iter()
            .flat_map(|v| v.as_object().into_iter().flat_map(|m| m.keys().cloned()))
            .collect::<Vec<_>>()
            .join("、");
        ctx.event("WARN",&format!("识别缺口：第 {nums} {unit}文字识别没读出，看图复核读出了{source}，重新作答（说明文字识别这里需要改进）"))?;
        if truthy(&readings) {
            add_to(t, "recovered", &readings);
            t["recovered_unit"] = unit.into();
        }
        let revised = teacher.answer(q, t, ctx.index, ctx.total)?;
        (answer, unknown) = segments::split_unclear(&revised);
    }
    let (ask, rest) = resend(unknown, &hidden, tile, lost);
    if !rest.is_empty() {
        ctx.event(
            "WARN",
            &format!(
                "识别缺口：第 {} {unit}仍待定，{}，不向学生要清晰版",
                rest.join("、"),
                if lost { "有一张照片只取到缩略图" } else { "未确认照片遮挡或模糊" }
            ),
        )?;
    }
    if ask.is_empty() {
        return Ok((answer, None));
    }
    let reasons: HashMap<_, _> = ask
        .iter()
        .map(|n| (n.to_string(), s(&hidden, n).to_string()))
        .collect();
    let why = reasons
        .values()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("、");
    ctx.event(
        "INFO",
        &format!(
            "第 {} {unit}照片上确实看不出（{why}），回复末尾请学生发清晰版本",
            ask.join("、")
        ),
    )?;
    Ok((
        answer,
        Some(UnclearPart {
            material: if ctx.total > 1 {
                s(t, "material").into()
            } else {
                String::new()
            },
            numbers: ask,
            reasons,
            unit: if t["type"] == "语法填空" {
                "空"
            } else {
                "题"
            }
            .into(),
        }),
    ))
}
pub fn request(ctx: &Review, model: &mut impl Models, parts: &[UnclearPart]) -> Result<String> {
    let fixed = segments::unclear_request(
        ctx.cfg.values["unclear_text"].as_str().unwrap_or_default(),
        parts,
    )
    .map_err(str::to_owned)?;
    if fixed.is_empty()
        || !truthy(&ctx.cfg.values["unclear_by_deepseek"])
        || parts
            .iter()
            .any(|p| p.reasons.values().any(|r| r == "只有答题卡"))
    {
        return Ok(fixed);
    }
    let detail = segments::unclear_request("{看不清处}", parts).map_err(str::to_owned)?;
    match model.resend_request(s(ctx.row, "student"), &detail, &fixed) {
        Ok(written) if written.starts_with(&detail) => {
            ctx.event(
                "INFO",
                &format!("请学生发清晰版本的话由 DeepSeek 写：{written}"),
            )?;
            Ok(written)
        }
        Ok(_) => Ok(fixed),
        Err(e) => {
            ctx.event(
                "WARN",
                &format!("DeepSeek 写重发话术失败（{e}），改用固定话术"),
            )?;
            Ok(fixed)
        }
    }
}
pub fn genre<T: Transport>(
    ctx: &Review,
    teacher: &mut Teacher<T>,
    q: &Value,
    t: &Value,
    body: &str,
) -> Result<Option<String>> {
    let refs = keys::task_references(q, t)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let fact = content::prompt_task(teacher.ocr, q, t, &refs);
    let expected = fact.as_ref().map(|v| s(v, "genre"));
    let said = genre::stated(body);
    let wrong = if !said.is_empty() && expected.is_some_and(|n| !said.contains(n)) {
        said.iter().copied().collect::<Vec<_>>().join("、")
    } else {
        String::new()
    };
    let conflict = genre::greeting(q, t, body);
    if wrong.is_empty() && conflict.is_empty() {
        return Ok(None);
    }
    let mut why = Vec::new();
    if !wrong.is_empty() {
        why.push(format!(
            "题面要求「{}」，讲解说成「{wrong}」",
            expected.unwrap()
        ));
    }
    if !conflict.is_empty() {
        why.push(conflict.clone());
    }
    ctx.event(
        "WARN",
        &format!("文体核对：{}，按原图重新作答", why.join("；")),
    )?;
    let mut revised = t.clone();
    revised["genre_fix"] = wrong.into();
    revised["salutation_fix"] = conflict.into();
    let answer = teacher.answer(q, &mut revised, ctx.index, ctx.total)?;
    if truthy(&t["unit"])
        && (answer.trim().is_empty() || !genre::greeting(q, t, &answer).is_empty())
    {
        ctx.event(
            "WARN",
            "文体核对：重答仍未给出与原卷称呼相符的范文，该篇保留待答",
        )?;
        return Ok(Some(String::new()));
    }
    let still = genre::stated(&answer);
    if !still.is_empty()
        && let Some(ex) = expected.filter(|ex| !still.contains(ex))
    {
        ctx.event(
            "WARN",
            &format!(
                "文体核对：重答后仍说成「{}」，题面要的是「{ex}」，按重答的发出",
                still.into_iter().collect::<Vec<_>>().join("、")
            ),
        )?;
    }
    Ok(Some(answer))
}
