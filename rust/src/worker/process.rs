//! Process a single model job against a worker-owned connection and the ticket revision it read.
use super::*;
use crate::{
    cursor::{documents, ledger::event_timestamp_value, writing_followup},
    planning::is_writing,
    question_payload::question_payload,
};
use answer_vision::{detector::PageOcr, ink, writing::binding};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
pub mod essays;
mod overlap;
mod photo_conflicts;
pub struct Resources<'a> {
    pub thumbs: &'a Path,
    pub verified: &'a Value,
    pub cloze: &'a Value,
}
pub trait Stages {
    fn grade(&mut self, ocr: &mut PageOcr, question: &Value, deadline: f64) -> WorkResult<Value>;
    fn classify(&mut self, ocr: &mut PageOcr, question: &Value) -> WorkResult<Value>;
    fn inventory(
        &mut self,
        ocr: &mut PageOcr,
        photos: &[Value],
        words: &str,
    ) -> WorkResult<Vec<Value>>;
    fn writing_capable(&mut self, store: &Store, st: &Settings) -> WorkResult<bool>;
    fn answer_by_plan(
        &mut self,
        db: &rusqlite::Connection,
        st: &Settings,
        ocr: &mut PageOcr,
        row: &Value,
        q: &mut Value,
    ) -> WorkResult<Option<(String, String)>>;
}
fn activity(store: &Store, row: &Value, text: &str) -> WorkResult<()> {
    store.put(
        &format!("activity:model:{}", qid(row)?),
        &json!({"what":text,"group":row["group_name"],"question_id":row["id"],"since":now()}),
    )?;
    Ok(())
}
fn resolve_documents(store: &Store, st: &Settings, row: &Value) -> WorkResult<()> {
    let id = qid(row)?;
    let group = s(&row["group_name"]);
    let db = store.connection();
    for m in rows(
        db,
        "SELECT id,text FROM messages WHERE question_id=? AND kind='text'",
        [id],
    )? {
        let Some((name, label)) = documents::unresolved(s(&m["text"])) else {
            continue;
        };
        let Some(card) = documents::card(&format!("{name}\n{label}")) else {
            continue;
        };
        let text =
            documents::message_text(&card, Path::new(s(&st.values["wecom_cache_root"])), now());
        if documents::unresolved(&text).is_some() {
            event(
                db,
                &iso(),
                "WARN",
                &format!(
                    "{group}：学生发来的文件《{name}》（{label}）在企业微信缓存里没找到，可能还没下载或文件太大没有自动下载；按没拿到内容作答"
                ),
                row,
            )?;
        } else if db.execute(
            "UPDATE messages SET text=? WHERE id=? AND question_id=? AND text=?",
            params![text, m["id"].as_i64(), id, s(&m["text"])],
        )? != 0
        {
            event(
                db,
                &iso(),
                "INFO",
                &format!("{group}：取到了学生发来的文件《{name}》的内容"),
                row,
            )?;
        }
    }
    Ok(())
}
fn ack(store: &Store, row: &Value) -> WorkResult<()> {
    store.connection().execute("UPDATE questions SET ack_state='DUE' WHERE id=? AND status='CLASSIFYING' AND updated_at IS ? AND ack_state NOT IN ('SENT','FAILED','DUE')",params![qid(row)?,row["updated_at"].as_f64()])?;
    Ok(())
}
#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn fs_ticket_092_partial_or_truncated_grading_never_ends_the_ticket() {
        let page = |id| json!({"kind":"image","question_id":1,"role":"student","id":id});
        let row = |id| json!({"question_id":1,"status":"GRADED","message_id":id});
        let mut q = json!({"id":1,"marking_check":true,"parts":[page(1),page(2),{"role":"context","kind":"image","id":3}],
       "grading":{"images":[row(2)]}});
        assert!(!checked_entire_batch(&q));
        q["grading"]["images"] = json!([row(2), row(2)]);
        assert!(!checked_entire_batch(&q));
        q["grading"]["images"] = json!([row(2), row(1)]);
        assert!(checked_entire_batch(&q));
        q["grading"]["images"][0]["status"] = "FAILED".into();
        assert!(!checked_entire_batch(&q));
        q["grading"]["images"][0] = row(1);
        q["grading"]["images"][1] = row(2);
        q["grading"]["images"][1]["question_id"] = 2.into();
        assert!(!checked_entire_batch(&q));
        q["parts"] = json!((1..=13).map(page).collect::<Vec<_>>());
        q["grading"]["images"] = json!((1..=12).map(row).collect::<Vec<_>>());
        assert!(!checked_entire_batch(&q));
    }

    #[test]
    fn fs_ticket_090_stale_aliases_and_unavailable_compositions_are_rechecked() {
        use answer_vision::checked_papers::fingerprint;
        let dir = tempfile::tempdir().unwrap();
        let essay = dir.path().join("draft.bmp");
        let independent = dir.path().join("reading.bmp");
        let pixels = |n| image::RgbImage::from_pixel(16, 24, image::Rgb([n, 2, 4]));
        pixels(7u8).save(&essay).unwrap();
        pixels(6u8).save(&independent).unwrap();
        let a = fingerprint(&essay).unwrap();
        let b = fingerprint(&independent).unwrap();
        let q = json!({"id":1,"marking_check":true,"reading":{"writing":false},"image_catalog":[
            {"id":1,"question_id":1,"image_path":essay,"text":"读后续写","sha256":b},
            {"id":2,"question_id":1,"image_path":independent,"text":"21. Why?\n22. What?\n23. Where?","image_sha256":a}
        ]});
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":1});
        let probe = |allowed: bool| {
            let scope = writing::images::Scope::with_history(store.connection(), &q, &[]);
            let page = &q["image_catalog"][1];
            let mut unused = |_: &Path| panic!("unexpected ink scan");
            let selection =
                grading_selection(&store, &row, &q, false, &scope, &mut unused).unwrap();
            assert_eq!(selection.len(), usize::from(allowed));
            assert_eq!(scope.permits_snapshot(page, &b), allowed);
            assert_eq!(scope.searchable(page), allowed);
            assert!(!scope.searchable(&q["image_catalog"][0]));
            assert!(scope.protects(&q["image_catalog"][0]));
        };
        probe(true);
        let held = dir.path().join("held.bmp");
        std::fs::rename(&essay, &held).unwrap();
        probe(false);
        std::fs::rename(&held, &essay).unwrap();
        probe(true);
    }

    #[test]
    fn fs_ticket_089_missing_or_stale_hash_cannot_disclose_a_writing_alias() {
        use image::{Rgb, RgbImage};
        let dir = tempfile::tempdir().unwrap();
        let file = |id| dir.path().join(format!("sample-{id}.bmp"));
        let page = |n| RgbImage::from_pixel(24, 16, Rgb([n, 80, 35]));
        page(11u8).save(file(1)).unwrap();
        page(11u8).save(file(2)).unwrap();
        page(23u8).save(file(3)).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":1});
        let print = "21. What happened?\n22. Which one?\n23. When?";
        let mut q = json!({"id":1,"reading":{"writing":false},"marking_check":true,"image_catalog":[
            {"id":1,"question_id":1,"image_path":file(1),"text":"读后续写"},
            {"id":2,"question_id":1,"image_path":file(2),"text":print},
            {"id":3,"question_id":1,"image_path":file(3),"text":print},
            {"id":4,"question_id":1,"text":print,"crop_source_id":2}
        ]});
        for reverse in [false, true] {
            if reverse {
                q["image_catalog"].as_array_mut().unwrap().reverse();
                q["image_catalog"][2]["image_sha256"] = "stale".into();
                q["image_catalog"][3]["sha256"] = "old".into();
            }
            let scope = writing::images::Scope::with_history(store.connection(), &q, &[]);
            for p in items(&q["image_catalog"]) {
                assert_eq!(scope.protects(p), p["id"] != 3, "page {}", p["id"]);
            }
            let mut unused = |_: &Path| panic!("unexpected page inspection");
            let selected = grading_selection(&store, &row, &q, false, &scope, &mut unused).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0]["id"], 3);
            let digest = answer_vision::checked_papers::fingerprint(&file(3)).unwrap();
            let private = answer_vision::checked_papers::fingerprint(&file(1)).unwrap();
            assert_eq!(selected[0]["_grade_sha256"], digest);
            assert!(scope.permits_snapshot(&selected[0], &digest));
            assert!(!scope.permits_snapshot(&selected[0], &private));
            assert!(items(&q["image_catalog"]).iter().all(|p| p.get("_grade_sha256").is_none()));
        }
    }

    #[test]
    fn fs_ticket_088_marking_check_keeps_only_independent_objective_pages() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":1});
        let mut q = json!({"id":1, "reading":{"writing":false}, "marking_check":true,
            "image_catalog":[
                {"id":1,"question_id":1,"text":"56. Start\n57. Next\n58. Last\n读后续写"},
                {"id":2,"question_id":1,"text":"My draft"},
                {"id":3,"question_id":1,"text":"21. Why?\n22. When?\n23. How?"}
            ]});
        let scope = writing::images::Scope::with_history(store.connection(), &q, &[]);
        let mut unused = |_: &Path| panic!("unnecessary image access");
        let selected = grading_selection(&store, &row, &q, false, &scope, &mut unused).unwrap();
        assert_eq!(selected, [q["image_catalog"][2].clone()]);
        assert_eq!(items(&q["image_catalog"]).len(), 3);
        q["reading"]["writing"] = true.into();
        let scope = writing::images::Scope::with_history(store.connection(), &q, &[]);
        assert!(grading_selection(&store, &row, &q, false, &scope, &mut unused).unwrap().is_empty());
    }
}

// Only a complete check of the student's own current photos can finish a
// ticket early. Mixed sheets, a truncated batch, or a duplicate row need a plan.
fn checked_entire_batch(q: &Value) -> bool {
    let mut expected = HashSet::new();
    for page in items(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "image" && p["role"] != "context")
    {
        let Some(id) = page["id"].as_i64() else {
            return false;
        };
        if page["question_id"] != q["id"] || !expected.insert(id) {
            return false;
        }
    }
    !expected.is_empty()
        && items(&q["grading"]["images"]).len() == expected.len()
        && items(&q["grading"]["images"]).iter().all(|row| {
            row["question_id"] == q["id"]
                && row["status"] == "GRADED"
                && row["message_id"]
                    .as_i64()
                    .is_some_and(|id| expected.remove(&id))
        })
}

fn grading_selection(
    store: &Store,
    row: &Value,
    q: &Value,
    pending: bool,
    scope: &writing::images::Scope,
    ink: &mut impl FnMut(&Path) -> Option<bool>,
) -> WorkResult<Vec<Value>> {
    if !items(&q["image_catalog"]).iter().any(|p| !scope.protects(p)) {
        return Ok(Vec::new());
    }
    // marking_check can reselect a page. Apply the disclosure check last,
    // keeping the complete catalogue for local OCR and official writing.
    let mut photos = marking::grading_photos(store, row, q, pending, ink)?;
    photos.retain_mut(|page| {
        if scope.protects(page) {
            return false;
        }
        // Bind the disclosure decision to the bytes used by the grader.
        // Keep the original catalogue unchanged for the writing pipeline.
        if scope.any() && !s(&page["image_path"]).is_empty() {
            let Some(digest) = scope.snapshot(page) else {
                return false;
            };
            if !scope.permits_snapshot(page, digest) {
                return false;
            }
            page["_grade_sha256"] = digest.into();
        }
        true
    });
    Ok(photos)
}

enum AfterGrade {
    Stop,
    Classify,
    Sentence(Value),
}

fn grade(
    store: &Store,
    st: &Settings,
    row: &Value,
    q: &mut Value,
    pending: bool,
    ocr: &mut PageOcr,
    stages: &mut impl Stages,
) -> WorkResult<AfterGrade> {
    let db = store.connection();
    let id = qid(row)?;
    if truthy(&st.values["local_intent_enabled"]) {
        let mut ink = |path: &Path| ink::has_marks(ocr, path, 1600).ok();
        q["marking_check"] = marking::marking_check(store, st, row, q, &mut ink)?.into();
        if truthy(&st.values["ack_text"])
            && matches!(q["intent"]["category"].as_u64(), Some(1..=6))
            && !truthy(&q["marking_check"])
        {
            ack(store, row)?;
        }
    }
    if pending {
        q["_writing_pending"] = true.into();
    }
    let candidate = match items(&q["image_catalog"]) {
        [page] if q["id"] == id && q["marking_check"] == false => {
            marking::local_sentence::request(q, page).map(|ask| (page, ask))
        }
        _ => None,
    };
    let u2 = truthy(&st.values["u2_enabled"]);
    let mut photos = Vec::new();
    if u2 || candidate.is_some() {
        let scope = writing::images::Scope::for_submission(db, q, &[], false);
        if let Some((page, ask)) = candidate
            && !scope.protects(page)
            && let Some(plan) = marking::local_sentence::plan(q, page, ask, ocr)
        {
            event(
                db,
                &iso(),
                "INFO",
                "已在本机核实学生点名的原句，直接按句法问题讲解",
                row,
            )?;
            return Ok(AfterGrade::Sentence(plan));
        }
        if u2 {
            let mut ink = |path: &Path| ink::has_marks(ocr, path, 1600).ok();
            photos = grading_selection(store, row, q, pending, &scope, &mut ink)?;
        }
    }
    if !photos.is_empty() {
        let mut input = q.clone();
        input["image_catalog"] = photos.into();
        activity(
            store,
            row,
            &format!("{} 看图判对错（{}）", crate::service::probes::reader_name(st), crate::service::probes::reader_model(st)),
        )?;
        let start = now();
        let since = store
            .get(&format!("deadline_from:{id}"))?
            .and_then(|v| v.as_f64())
            .filter(|v| *v != 0.)
            .or_else(|| event_timestamp_value(&row["created_at"]))
            .unwrap_or(start);
        let deadline = super::grade::window::annotate(
            &mut input,
            since,
            st.values["answer_deadline_minutes"].as_f64().unwrap_or(60.),
            row["updated_at"].as_f64().unwrap_or(since),
        );
        let mut grade = stages.grade(ocr, &input, deadline)?;
        if truthy(&grade["retry_budget_expired"]) {
            event(
                db,
                &iso(),
                "WARN",
                "看图判对错重试时段已过，沿用成功图片和本轮可取的缓存继续作答",
                row,
            )?;
        }
        let delay = grade["retry_seconds"].as_f64().filter(|v| *v != 0.);
        if let Some(delay) = delay {
            if now() + delay >= deadline {
                event(
                    db,
                    &iso(),
                    "WARN",
                    &format!(
                        "看图判对错再等 {delay} 秒会超出答题时限，未看成的图不再等，先按现有结果作答"
                    ),
                    row,
                )?;
                grade["retry_seconds"] = Value::Null;
            } else {
                if db.execute("UPDATE questions SET grading=?,status='READY',next_try_at=?,last_error='U2_RETRY_PENDING' WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![grade.to_string(),now()+delay,id,row["updated_at"].as_f64()])?!=0{
                    event(db,&iso(),"WARN",&format!("部分图片尚未识别，{delay} 秒后继续"),row)?;
                }
                return Ok(AfterGrade::Stop);
            }
        }
        if db.execute("UPDATE questions SET grading=?,last_error=CASE WHEN last_error='U2_RETRY_PENDING' THEN NULL ELSE last_error END WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![grade.to_string(),id,row["updated_at"].as_f64()])?==0{return Ok(AfterGrade::Stop)}
        event(
            db,
            &iso(),
            if matches!(s(&grade["status"]), "GRADED" | "NO_IMAGE") {
                "INFO"
            } else {
                "WARN"
            },
            &format!(
                "看图判对错（{}）：{}（{} 秒）",
                crate::service::probes::reader_name(st),
                s(&grade["note"]),
                (now() - start).round_ties_even()
            ),
            row,
        )?;
        for p in items(&grade["images"]) {
            for w in items(&p["mark_warnings"]) {
                event(
                    db,
                    &iso(),
                    "WARN",
                    &format!("图片 {} 的批改标记：{}", p["image"], s(w)),
                    row,
                )?;
            }
        }
        q["grading"] = grade;
        if truthy(&q["marking_check"])
            && checked_entire_batch(q)
            && marking::settle(store, st, row, &q["grading"])?
        {
            return Ok(AfterGrade::Stop);
        }
    }
    if truthy(&q["marking_check"]) && truthy(&st.values["ack_text"]) {
        ack(store, row)?;
    }
    Ok(AfterGrade::Classify)
}
fn classified(
    store: &Store,
    st: &Settings,
    row: &Value,
    q: &mut Value,
    ocr: &mut PageOcr,
    stages: &mut impl Stages,
    model: &impl LocalModel,
) -> WorkResult<bool> {
    let id = qid(row)?;
    let db = store.connection();
    let pending = essay_history::pending_from_history(db, row, q, Local::now())?;
    let after = grade(store, st, row, q, !pending.is_empty(), ocr, stages)?;
    let start = now();
    let mut plan = match after {
        AfterGrade::Stop => return Ok(false),
        AfterGrade::Sentence(plan) => plan,
        AfterGrade::Classify => {
            activity(
                store,
                row,
                &format!(
                    "DeepSeek 判断题型、拆讲解任务（{}）",
                    s(&st.values["classify_model"])
                ),
            )?;
            stages.classify(ocr, q)?
        }
    };
    if makeup::skip_if_complete(db, row, "CLASSIFYING", &plan)? {
        return Ok(false);
    }
    let omissions = crate::planning::classifier::coverage::bind(ocr, q, &mut plan);
    let supplement = store
        .get(&format!("supplement_of:{id}"))?
        .unwrap_or_default();
    let cache_makeup = q["context_plan"]["cache_photo_makeup"] == true;
    // A teacher who adds a photo wants it explained. A page the program found by itself may have
    // nothing on it that was asked.
    let late = q["context_plan"]["late_original"] == true;
    if !truthy(&plan["needs_answer"]) && pending.is_empty() && !truthy(&supplement) && (!cache_makeup || late) {
        if truthy(&q["missing_originals"]) {
            photo_conflicts::request_only(store, row, "CLASSIFYING", truthy(&st.values["ack_text"]))?;
            return Ok(false);
        }
        if db.execute("UPDATE questions SET status='IGNORED',reason=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![s(&plan["reason"]),id,row["updated_at"].as_f64()])?!=0{event(db,&iso(),"INFO",&format!("DeepSeek 判断不需要讲解：{}",s(&plan["reason"])),row)?;}
        return Ok(false);
    }
    if truthy(&q["intent"]) {
        let revised =
            local_intent::recheck(&q["intent"], items(&plan["tasks"]), items(&q["history"]));
        if revised != q["intent"] {
            if db.execute("UPDATE questions SET intent_result=? WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![revised.to_string(),id,row["updated_at"].as_f64()])?==0{return Ok(false)}
            event(
                db,
                &iso(),
                "INFO",
                &format!(
                    "意图更正：{} → 新题（讲的内容和此前问过的不是一类）",
                    revised["corrected_from"]
                ),
                row,
            )?;
            q["intent"] = revised;
        }
    }
    let Some((mut ts, mut ctx)) = essays::plan(
        store,
        st,
        row,
        q,
        &mut plan,
        ocr,
        stages,
        model,
        pending,
        &supplement,
    )?
    else {
        return Ok(false);
    };
    let passage_notes = crate::planning::classifier::passage_pages::attach(q, &mut ts, &mut ctx);
    if let Some(delivered) = store
        .get(&format!("delivered_before:{id}"))?
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
    {
        for t in &mut ts {
            t["focus"]=format!("（学生在讲解发送途中补发了之前缺的内容。下面这些已经发给学生了，不要重复：开头先说一句“收到你补发的了，接着讲”，再讲之前没法讲、现在补全的部分；已经讲过的最多一句带过。已发出的讲解：{}）{}",crate::brain::tail(&delivered,3000),s(&t["focus"])).into();
        }
    }
    let missing = truthy(&plan["context_missing"]) && !truthy(&q["missing_originals"]);
    let searched = truthy(&row["context_searched"]);
    if missing && searched {
        ctx["question_text_missing"] = true.into()
    }
    ctx["catalog_ids"] = json!(
        items(&q["image_catalog"])
            .iter()
            .map(|p| &p["id"])
            .collect::<Vec<_>>()
    );
    if cache_makeup {
        for key in ["photo_makeup_of", "cache_photo_makeup", "source_question_ids"] {
            ctx[key] = q["context_plan"][key].clone();
        }
        if late {
            ctx["late_original"] = true.into();
        }
    }
    if let Some(p) = q.get("writing_recheck_photos") {
        ctx["writing_recheck_photos"] = p.clone()
    }
    if db.execute("UPDATE questions SET status='CLASSIFIED',kind=?,targets=?,reason=?,plan=?,context_plan=?,ack_state=CASE WHEN ack_state IN ('SENT','FAILED') THEN ack_state ELSE ? END WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![s(&plan["type"]),s(&plan["targets"]),s(&plan["reason"]),json!(ts).to_string(),ctx.to_string(),if truthy(&st.values["ack_text"]){"DUE"}else{"SKIPPED"},id,row["updated_at"].as_f64()])?==0{return Ok(false)}
    q["context_plan"] = ctx;
    for warning in omissions {
        event(db, &iso(), "WARN", &warning, row)?;
    }
    for note in passage_notes {
        event(db, &iso(), "INFO", &note, row)?;
    }
    let parts = if ts.len() > 1 {
        format!(
            "，拆成 {} 个讲解任务：{}",
            ts.len(),
            ts.iter()
                .map(|t| format!("{} {}", s(&t["type"]), s(&t["targets"])))
                .collect::<Vec<_>>()
                .join("；")
        )
    } else {
        String::new()
    };
    event(
        db,
        &iso(),
        "INFO",
        &format!(
            "{}：{} 问的是{}（{}）{parts}（{} 秒）",
            s(&row["group_name"]),
            s(&row["student"]),
            s(&plan["type"]),
            s(&plan["targets"]),
            (now() - start).round_ties_even()
        ),
        row,
    )?;
    if missing && !searched {
        if db.execute("UPDATE questions SET status='NEEDS_CONTEXT' WHERE id=? AND status='CLASSIFIED' AND updated_at IS ?",params![id,row["updated_at"].as_f64()])?!=0{event(db,&iso(),"INFO",&format!("{}：{} 的问题缺少题面，往前翻聊天记录补语境",s(&row["group_name"]),s(&row["student"])),row)?;}
        return Ok(false);
    }
    Ok(true)
}
pub fn model_job(
    store: &mut Store,
    st: &Settings,
    id: i64,
    res: &Resources,
    ocr: &mut PageOcr,
    local: &impl LocalModel,
    stages: &mut impl Stages,
) -> WorkResult<()> {
    let Some(mut row) = rows(
        store.connection(),
        "SELECT * FROM questions WHERE id=? AND status IN ('READY','CLASSIFIED')",
        [id],
    )?
    .pop() else {
        return Ok(());
    };
    let mut phase = s(&row["status"]).to_owned();
    let out = (|| -> WorkResult<()> {
        if !photo_conflicts::check(store, &mut row, res.thumbs, &st.home,
            Path::new(s(&st.values["wecom_cache_root"])),
            st.values["image_lookback_hours"].as_f64().unwrap_or(72.) as i64,
            |path| answer_vision::paper::original_text(ocr, path).unwrap_or_default())? {
            return Ok(());
        }
        phase = s(&row["status"]).into();
        if phase == "READY" {
            resolve_documents(store, st, &row)?
        }
        let mut q = question_payload(store, &row, st, res.thumbs, ocr, res.verified, res.cloze)?;
        photo_conflicts::exclude_missing(store, &mut q)?;
        let lost = truthy(&q["missing_originals"]);
        let remaining = q["context_plan"]["remaining_makeup"] == true;
        if lost
            && !items(&q["parts"]).iter().any(|m| {
                (m["question_id"] == id
                    || remaining && m["question_id"] == q["context_plan"]["photo_makeup_of"])
                    && m["role"] == "student"
                    && (m["kind"] == "image"
                        || m["kind"] == "text" && !s(&m["text"]).trim().is_empty())
            })
        {
            photo_conflicts::request_only(store, &row, &phase, truthy(&st.values["ack_text"]))?;
            return Ok(());
        }
        let decision = if (lost || remaining || q["context_plan"]["cache_photo_makeup"] == true)
            && phase == "READY"
        {
            // Plan with the remaining pages even if the incomplete batch looks
            // like a reminder or an acknowledgement to the local text router.
            if remaining {
                q["reading"] = parsed(&row["intent_result"])["reading"].clone();
            }
            let claimed = store.connection().execute("UPDATE questions SET status='CLASSIFYING'
                WHERE id=? AND status='READY' AND updated_at IS ?",params![id,row["updated_at"].as_f64()])?;
            Ok(if claimed != 0 { IntakeOutcome::Plan } else { IntakeOutcome::Stop })
        } else if lost || remaining {
            Ok(IntakeOutcome::Classified)
        } else {
            begin(store, st, &mut row, &mut q, local, now())
        };
        // begin can fail before or after claiming this revision; retry only the state it really owns.
        let expected = rows(
            store.connection(),
            "SELECT status FROM questions WHERE id=? AND updated_at IS ?",
            params![id, row["updated_at"].as_f64()],
        )?;
        if let Some(cur) = expected.first() {
            phase = s(&cur["status"]).to_owned();
        }
        match decision? {
            IntakeOutcome::Stop => return Ok(()),
            IntakeOutcome::Plan => {
                if !classified(store, st, &row, &mut q, ocr, stages, local)? {
                    return Ok(());
                }
                phase = "CLASSIFIED".into();
                let Some(latest)=rows(store.connection(),"SELECT * FROM questions WHERE id=? AND status='CLASSIFIED' AND updated_at IS ?",params![id,row["updated_at"].as_f64()])?.pop()else{return Ok(())};
                row = latest;
            }
            IntakeOutcome::Classified => {}
        }
        if store.connection().execute("UPDATE questions SET status='ANSWERING' WHERE id=? AND status='CLASSIFIED' AND updated_at IS ?",params![id,row["updated_at"].as_f64()])?==0{return Ok(())}
        phase = "ANSWERING".into();
        let start = now();
        let db = store.connection();
        let Some((mut body, summary)) = stages.answer_by_plan(db, st, ocr, &row, &mut q)? else {
            return Ok(());
        };
        if lost {
            body.push_str("\n\n");
            body.push_str(photo_conflicts::REQUEST);
            if let Some(frozen) = q["_answer_messages"].as_array_mut().filter(|v| !v.is_empty()) {
                frozen.push(photo_conflicts::REQUEST.into());
            }
        }
        let checks = items(&q["_task_checks"]);
        let (needs_review, note) = if checks.is_empty() {
            let note = crate::service::question_review::check_summary(&body, &summary, false);
            (
                !note.starts_with("讲解与汇总相符") && !note.starts_with("无题号答案"),
                note,
            )
        } else {
            let check = checks.iter().any(|c| truthy(&c["review"]));
            let notes = checks
                .iter()
                .map(|c| format!("{}：{}", s(&c["material"]), s(&c["note"])))
                .collect::<Vec<_>>()
                .join("；");
            (
                check,
                format!(
                    "{}{}",
                    if check {
                        "需核对（逐篇）："
                    } else {
                        "讲解核对（逐篇）："
                    },
                    notes
                ),
            )
        };
        let frozen = &q["_answer_messages"];
        let messages = truthy(frozen).then(|| frozen.to_string());
        let tx = store.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(live) = rows(&tx, "SELECT * FROM questions WHERE id=? AND status='ANSWERING' AND updated_at IS ?",
            params![id,row["updated_at"].as_f64()])?.pop() else { return Ok(()) };
        tx.execute("DELETE FROM kv WHERE key=?", [format!("writing_progress:{id}")])?;
        if overlap::skip_publication(&tx, &live)? {
            tx.commit()?;
            return Ok(());
        }
        if tx.execute("UPDATE questions SET status='ANSWERED',answer=?,answer_messages=?,summary=?,check_note=?,sent_segments=0,context_plan=?,last_error=NULL WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![body,messages,summary,note,q["context_plan"].to_string(),id,row["updated_at"].as_f64()])?!=0{
            let parts=if truthy(frozen){items(frozen).len()}else{crate::segments::segments(&body,st.values["max_message_chars"].as_i64().unwrap_or(1500)).len()};
            event(&tx,&iso(),if needs_review{"WARN"}else{"INFO"},&format!("{}：{} 的回答已生成（{} 字，{parts} 段，用时 {} 秒；核对：{note}）",s(&row["group_name"]),s(&row["student"]),body.chars().count(),(now()-start).round_ties_even()),&row)?;
        }
        tx.commit()?;
        Ok(())
    })();
    store.connection().execute(
        "DELETE FROM kv WHERE key=?",
        [format!("activity:model:{id}")],
    )?;
    if let Err(error) = out
        && matches!(
            phase.as_str(),
            "READY" | "CLASSIFYING" | "CLASSIFIED" | "ANSWERING"
        )
    {
        retry(store, &row, &phase, &error.to_string(), true, st, now())?
    }
    Ok(())
}
