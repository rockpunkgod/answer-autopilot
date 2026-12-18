//! Run the grade stage on the current and explicitly linked originals in the student's catalogue.
use super::{items, now};
use crate::{
    brain::model,
    config::{Settings, truthy},
    service::log::Log,
    usage::Usage,
};
use answer_vision::{checked_papers, detector::PageOcr, grade_page::Grader};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
pub(super) mod window;

const PAGE_LIMIT: usize = 12;
fn selected<'a>(q: &'a Value, previous: &HashMap<i64, &Value>, model: &str) -> Vec<&'a Value> {
    let photos = items(&q["image_catalog"]);
    let current = photos.iter().filter(|p| p["question_id"] == q["id"]);
    let links = items(&q["parts"])
        .iter()
        .filter_map(|p| p["quoted"]["question_id"].as_i64())
        .collect::<BTreeSet<_>>();
    let only_linked = !links.is_empty() || q["intent"]["category"] == 1;
    let earlier = photos.iter().rev().filter(|p| {
        p["question_id"] != q["id"]
            && (!only_linked
                || p["question_id"]
                    .as_i64()
                    .is_some_and(|id| links.contains(&id)))
    });
    // Keep the same request quota. A previous success may still need
    // signature checks, but cannot crowd out a late current page.
    let mut pages: Vec<_> = current.collect();
    if pages.len() <= PAGE_LIMIT {
        pages.extend(earlier.take(PAGE_LIMIT - pages.len()));
        return pages;
    }

    let prior = |p: &Value| {
        p["id"]
            .as_i64()
            .and_then(|id| previous.get(&id).copied())
            .filter(|old| old["question_id"] == q["id"])
    };
    pages.sort_by_cached_key(|p| {
        let Some(old) = prior(p) else { return 0 };
        if old["source_key"].is_string() {
            let digest = checked_papers::page_digest(p);
            if !digest.is_empty()
                && old["source_key"] != answer_vision::grade_page::source_key(&digest, model)
            {
                return 0;
            }
        }
        if old["status"] == "FAILED" && truthy(&old["retryable"]) {
            1
        } else {
            2
        }
    });
    let mut offered = 0;
    pages.retain(|p| {
        offered += 1;
        offered <= PAGE_LIMIT || prior(p).is_some()
    });
    pages
}
pub fn run(
    ocr: &mut PageOcr,
    settings: &Settings,
    q: &Value,
    verified: &Value,
    cloze: &Value,
    deadline: Option<f64>,
    rt: &Path,
    models: &Path,
) -> Value {
    let log = Log::new(&settings.home);
    let warn = |text: &str| log.write("WARNING", "autopilot", text);
    let mut usage = Usage::new(&settings.home);
    if let Some(id) = q["id"].as_i64() {
        usage = usage.for_question(id);
    }
    let ask = model::u2_reader(settings, usage, "_ask_grade");
    let (file, variable) = if crate::service::probes::reads_with_deepseek(settings) {
        ("deepseek.key", "DEEPSEEK_API_KEY")
    } else {
        ("u2.key", "UNISOUND_API_KEY")
    };
    let has_key = !crate::settings_view::key(&settings.home, file, variable).is_empty();
    let g = Grader {
        home: &settings.home,
        model: crate::service::probes::reader_model(settings),
        timeout: Duration::from_secs_f64(
            settings.values["u2_timeout_seconds"]
                .as_f64()
                .unwrap_or(300.)
                .max(1.),
        ),
        has_key,
        max_attempts: settings.values["max_attempts"].as_u64().unwrap_or(4),
        verified,
        cloze,
        ask: &ask,
        warn: &warn,
    };
    run_with(ocr,q,truthy(&settings.values["u2_enabled"]),&g,deadline,rt,models)
}
pub fn run_with(ocr:&mut PageOcr,q:&Value,enabled:bool,g:&Grader,deadline:Option<f64>,rt:&Path,models:&Path)->Value{
    let has_key=g.has_key;let warn=g.warn;
    let mut result = json!({"status":"DISABLED","note":"未开启","images":[]});
    if !enabled {
        return result;
    }
    let previous: HashMap<_, _> = items(&q["grading"]["images"])
        .iter()
        .filter_map(|r| Some((r["message_id"].as_i64()?, r)))
        .collect();
    let photos = selected(q, &previous, g.model);
    if photos.is_empty() {
        result["status"] = "NO_IMAGE".into();
        result["note"] = if items(&q["image_catalog"]).is_empty() {
            "没有图片"
        } else {
            "本题没有关联图片"
        }
        .into();
        return result;
    }
    let cache_only = Grader { has_key: false, ..*g };
    let (started, wall) = (Instant::now(), now());
    let index = AtomicUsize::new(0);
    let collect = |ocr: &mut PageOcr| {
        let mut out = Vec::new();
        loop {
            let idx = index.fetch_add(1, Ordering::Relaxed);
            let Some(&photo) = photos.get(idx) else { break };
            let old = photo["id"]
                .as_i64()
                .and_then(|id| previous.get(&id).copied())
                .unwrap_or(&Value::Null);
            let end = deadline.map(|stop| {
                started + Duration::from_secs_f64((window::for_page(photo, stop) - wall).max(0.))
            });
            if let Some(saved) = window::deferred(old, photo, now(), g.model) {
                out.push(saved);
                continue;
            }
            let grader = if idx < PAGE_LIMIT { g } else { &cache_only };
            let mut row = grader.one(ocr, photo, old, end);
            window::mark_retry(&mut row, now());
            out.push(row);
        }
        out
    };
    let mut records = thread::scope(|scope| {
        let threads = (1..photos.len().min(4))
            .map(|_| {
                scope.spawn(|| match PageOcr::open(rt, models) {
                    Ok(mut local) => collect(&mut local),
                    Err(e) => {
                        warn(&format!(
                            "额外看图线程初始化失败，由本轮其他线程继续读取原图：{e}"
                        ));
                        vec![]
                    }
                })
            })
            .collect::<Vec<_>>();
        let mut out = collect(ocr);
        for t in threads {
            out.extend(t.join().expect("看图线程异常退出"));
        }
        out
    });
    records.sort_by_key(|r| r["image"].as_i64().unwrap_or(0));
    let graded = records.iter().filter(|r| r["status"] == "GRADED").count();
    result["status"] = if graded == records.len() {
        "GRADED"
    } else if graded == 0 {
        "FAILED"
    } else {
        "PARTIAL"
    }
    .into();
    if records.iter().any(|r| truthy(&r["retry_budget_expired"])) {
        result["retry_budget_expired"] = true.into();
    }
    let (retry, expired) = window::fit(&mut records, &photos, deadline, now());
    if has_key && expired {
        result["retry_budget_expired"] = true.into();
    }
    result["images"] = records.into();
    if !has_key && graded == 0 {
        result["status"] = "MISSING_KEY".into();
        result["note"] = "没有配置看图模型的 Key，已保留各图已有记录".into();
        return result;
    }
    if has_key && let Some(delay) = retry {
        result["retry_seconds"] = delay.into();
    }
    result["note"] = checked_papers::headline(&result).into();
    result
}

#[test]
fn fs_ticket_100_late_photo_does_not_lose_its_place_to_completed_pages() {
    let photos = (1..=14)
        .map(|id| json!({"id":id,"question_id":41,"image_number":id}))
        .collect::<Vec<_>>();
    let q = json!({"id":41,"image_catalog":photos});
    let first = selected(&q, &HashMap::new(), "old-model");
    assert_eq!(first.len(), PAGE_LIMIT);
    let saved = json!({"status":"GRADED","question_id":41});
    let prev = (1..=12).map(|id| (id, &saved)).collect();
    let batch = selected(&q, &prev, "old-model");
    assert_eq!(batch.len(), 14);
    assert_eq!(batch[0]["id"], 13);
    assert_eq!(batch[1]["id"], 14);
    assert!(
        batch[PAGE_LIMIT..]
            .iter()
            .all(|p| p["id"].as_i64().unwrap() <= 12)
    );
    let exhausted = json!({"status":"FAILED","retryable":false,"question_id":41});
    let failures = (1..=12).map(|id| (id, &exhausted)).collect();
    let retry = selected(&q, &failures, "old-model");
    assert_eq!(retry[0]["id"], 13);
    assert_eq!(retry[1]["id"], 14);
}
