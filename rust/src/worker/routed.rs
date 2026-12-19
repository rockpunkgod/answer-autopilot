//! Run one group-owned job. The dispatcher already owns recovery, due-time selection and
//! per-ticket serialization, so starting a job must never reset other workers' tickets.
use super::*;
use crate::{
    answer_flow::{self, Review, prepare},
    brain::{self, Hosted, Transport, model},
    group_routing,
    model_prompts::{AnswerPrompts, PlanningOrder},
    service::{self, log::Log, probes},
    usage::Usage,
};
use answer_vision::{
    detector::PageOcr,
    writing::{self as composition, InventorySettings},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) mod writing_retry;

struct NativeStages<'a, T> {
    settings: &'a Settings,
    sources: process::Resources<'a>,
    runtime: &'a Path,
    models: &'a Path,
    prompts: AnswerPrompts,
    order: PlanningOrder,
    transport: T,
    local: &'a local_intent::Ollama,
    log: &'a Log,
    usage: Usage,
}

impl<T: Transport> process::Stages for NativeStages<'_, T> {
    fn grade(&mut self, ocr: &mut PageOcr, q: &Value, deadline: f64) -> WorkResult<Value> {
        Ok(grade::run(
            ocr,
            self.settings,
            q,
            self.sources.verified,
            self.sources.cloze,
            Some(deadline),
            self.runtime,
            self.models,
        ))
    }
    fn classify(&mut self, ocr: &mut PageOcr, q: &Value) -> WorkResult<Value> {
        let st = self.settings;
        let mut planner = crate::planning::classifier::Planner {
            order: &self.order,
            verified: self.sources.verified,
            cloze: self.sources.cloze,
            ocr,
        };
        Ok(planner.classify(q, |messages, timeout, purpose| {
            self.transport.complete(
                brain::Request {
                    model: s(&st.values["classify_model"]),
                    json: true,
                    timeout,
                    attempts: 4,
                    max_tokens: None,
                    purpose: purpose.unwrap_or("classify"),
                    effort: None,
                },
                messages,
            )
        })?)
    }
    fn inventory(
        &mut self,
        ocr: &mut PageOcr,
        pictures: &[Value],
        words: &str,
    ) -> WorkResult<Vec<Value>> {
        let st = self.settings;
        let cfg = InventorySettings {
            base_url: s(&st.values["deepseek_base_url"]),
            data_dir: &st.home,
            side: st.values["writing_image_side"].as_u64().unwrap_or(2048) as u32,
            max_tokens: st.values["writing_inventory_max_tokens"]
                .as_u64()
                .unwrap_or(24000) as u32,
        };
        let model = brain::inventory_model(&st.values);
        composition::inventory(ocr, &cfg, pictures, words, |prompt, content, limit| {
            brain::inventory(&mut self.transport, model, prompt, content, limit.into())
                .map_err(Into::into)
        })
        .map_err(|e| e.to_string().into())
    }
    fn writing_capable(&mut self, db: &Store, st: &Settings) -> WorkResult<bool> {
        let probe = db.get("writing_vision_status")?.unwrap_or(Value::Null);
        Ok(answer_vision::choice_visual::original_pages_available(
            truthy(&st.values["writing_vision"]),
            s(&st.values["deepseek_base_url"]),
            probes::vision_model(st),
            &probe,
        ))
    }
    fn answer_by_plan(
        &mut self,
        db: &rusqlite::Connection,
        st: &Settings,
        ocr: &mut PageOcr,
        row: &Value,
        q: &mut Value,
    ) -> WorkResult<Option<(String, String)>> {
        let context = Review {
            cfg: st,
            db,
            row,
            index: 1,
            total: 1,
        };
        let (mut tasks, missing) = match prepare::bind(&context, q)? {
            prepare::Plan::Reply(reply) => return Ok(Some((reply, String::new()))),
            prepare::Plan::Changed => return Ok(None),
            prepare::Plan::Tasks { tasks, missing } => (tasks, missing),
        };
        let bundle = service::bundle_dir(&std::env::current_exe()?);
        let result = search_native::enrich::run(
            ocr,
            st,
            q,
            &tasks,
            &bundle.join("verified_papers.json"),
            db,
        )?;
        let revision = row["updated_at"].as_f64();
        let id = qid(row)?;
        if let Some(ref result) = result {
            if db.execute("UPDATE questions SET search_result=? WHERE id=? AND updated_at IS ? AND status='ANSWERING'",
                params![result.to_string(),id,revision])?==0{return Ok(None);}
            q["search_result"] = result.clone();
            let note = s(&result["note"]);
            context.event(
                if note.contains("不可用") || note.contains("搜题结果不可信") {
                    "WARN"
                } else {
                    "INFO"
                },
                &format!("原图搜题：{note}"),
            )?;
        }
        if matches!(
            s(&q["context_plan"]["scope"]),
            "all_batch" | "remaining_batch"
        ) && !truthy(&q["context_plan"]["writing_units"])
            // Kept after a search that found nothing: the words are still all there is to go by.
            && !truthy(&q["context_plan"]["question_text_missing"])
            && items(&q["cleaned_images"])
                .iter()
                .any(|p| !truthy(&p["matched_blank_hints"]))
        {
            let mut plan = self.classify(ocr, q)?;
            if makeup::skip_if_complete(db, row, "ANSWERING", &plan)? {
                return Ok(None);
            }
            let omissions = crate::planning::classifier::coverage::bind(ocr, q, &mut plan);
            if !items(&plan["tasks"]).is_empty() {
                let catalog_ids = q["context_plan"]["catalog_ids"].clone();
                let mut updated = plan["context_plan"].clone();
                updated["catalog_ids"] = catalog_ids;
                let (kind, targets) = if updated["remaining_makeup"] == true {
                    (&plan["type"], &plan["targets"])
                } else {
                    (&row["kind"], &row["targets"])
                };
                if db.execute("UPDATE questions SET plan=?,context_plan=?,kind=?,targets=? WHERE id=? AND updated_at IS ? AND status='ANSWERING'",
                    params![plan["tasks"].to_string(),updated.to_string(),kind.as_str(),targets.as_str(),id,revision])?==0{return Ok(None);}
                tasks = items(&plan["tasks"]).to_vec();
                for warning in omissions {
                    context.event("WARN", &warning)?;
                }
                q["context_plan"] = updated;
            }
        }
        // Replanning may have introduced an essay. Build both the figure
        // permissions and the writing checkpoint from the final plan.
        let ask = model::u2_reader(st, self.usage.clone(), "_ask_figure");
        // The figure reader also handles unnumbered full-page fallbacks.
        // Never give that reader access to a protected catalogue.
        let allow_figures = truthy(&st.values["u2_enabled"])
            && !writing::images::Scope::has_writing(db, q, &tasks);
        let mut requests = writing_retry::WritingRetry::new(
            &mut self.transport,
            db,
            id,
            revision,
            tasks.iter().filter(|t| truthy(&t["unit"])).take(2).count() == 2,
        );
        let mut teacher = model::Teacher {
            st,
            ocr,
            prompts: &mut self.prompts,
            order: &self.order,
            verified: self.sources.verified,
            cloze: self.sources.cloze,
            transport: &mut requests,
            figure_reader: allow_figures.then_some(&ask),
            log: self.log,
            concluded: Vec::new(),
            drafting: false,
        };
        Ok(answer_flow::execute::run(
            &context,
            &mut teacher,
            self.local,
            q,
            tasks,
            &missing,
        )?)
    }
}

pub fn run(st: &Settings, group: &str, job: Job, exe: &Path) -> WorkResult<()> {
    let id = match job {
        Job::Model(id) | Job::Review(id) => id,
    };
    group_routing::require_group(st, group)?;
    let path = st.home.join("autopilot.db");
    let ro =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    group_routing::require_ticket(&ro, st, group, id)?;
    drop(ro);
    run_native(st, job, exe)
}

pub fn run_native(st: &Settings, job: Job, exe: &Path) -> WorkResult<()> {
    let id = match job {
        Job::Model(id) | Job::Review(id) => id,
    };
    let mut db = Store::open(&st.home.join("autopilot.db"))?;
    if matches!(job, Job::Review(_)) && db.get("paused")?.as_ref().is_some_and(truthy) {
        return Ok(());
    }
    if matches!(job, Job::Model(_)) && !start_model(&mut db, st, id, Utc::now())? {
        return Ok(());
    }
    let local = local_intent::Ollama::new(st)?;
    if matches!(job, Job::Review(_)) {
        return review::supplement(&mut db, id, &local);
    }
    let (runtime, models) = service::ocr_files(exe);
    let bundle = service::bundle_dir(exe);
    let thumbs = st.home.join("thumbs");
    let verified = serde_json::from_slice(&fs::read(bundle.join("verified_papers.json"))?)?;
    let cloze = serde_json::from_slice(&fs::read(bundle.join("cloze_transcripts.json"))?)?;
    let mut ocr = PageOcr::open(&runtime, &models).map_err(|e| e.to_string())?;
    let log = Log::new(&st.home);
    let usage = Usage::new(&st.home).for_question(id);
    let sources = || process::Resources {
        thumbs: &thumbs,
        verified: &verified,
        cloze: &cloze,
    };
    let mut stages = NativeStages {
        settings: st,
        sources: sources(),
        runtime: &runtime,
        models: &models,
        prompts: AnswerPrompts::new(PathBuf::from(s(&st.values["skill_root"])), bundle),
        order: PlanningOrder::default(),
        transport: Hosted {
            settings: st,
            usage: usage.clone(),
            log: &log,
        },
        local: &local,
        log: &log,
        usage,
    };
    process::model_job(&mut db, st, id, &sources(), &mut ocr, &local, &mut stages)
}
