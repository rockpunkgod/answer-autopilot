//! Recheck the final page assignments after scope narrowing and exam-number
//! remapping, including a second plan made after paper search.
use super::*;
use crate::worker::marking::{asked_answer, asked_mark, writing_page};
use answer_vision::mark_geometry::review::{self, Review};
use sha2::{Digest, Sha256};

fn general(q: &Value, plan: &Value) -> bool {
    let r = &q["reading"];
    if !q["id"].is_i64()
        || r["find_wrong"] != true
        || truthy(&r["writing"])
        || truthy(&r["skip"])
        || truthy(&r["scoped_skip"]["numbers"])
        || truthy(&r["explain"])
        || truthy(&r["resend"])
        || truthy(&r["ack_only"])
        || truthy(&r["material_study_only"])
        || truthy(&q["resend"])
        || truthy(&q["intent"]["requested_material"])
        || q["intent"]["material_source_question_id"].is_i64()
        || [&q["context_plan"], &plan["context_plan"]].iter().any(|c| {
            truthy(&c["manual_kind"])
                || truthy(&c["remaining_makeup"])
                || truthy(&c["photo_makeup_of"])
                || truthy(&c["cache_photo_makeup"])
                || c["scope"] == "remaining_batch"
        })
        || items(&plan["tasks"]).iter().any(|t| {
            is_writing(s(&t["type"]))
                || truthy(&t["clarify_photo_number"])
                || truthy(&t["quoted_reading"])
        })
        || photo_pointer::has_pointer(q)
    {
        return false;
    }
    static LIMITED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"[只仅圈划勾标第]|红笔|打叉|这[道题空俩]|[一二两俩三四五六七八九十\d]\s*(?:错题|[个道题空处张页篇])|不用|不必|不需要|不要|别讲|已懂|上次|之前|上一|那几|[这那][篇张页]|前面|后面|最后|开头|结尾|上面|下面|[首末][张页篇]|[左右][边侧栏]|[《》]|阅读|语法|七选五|完形|作文"
    ).unwrap()
    });
    let mut wrong = false;
    for p in items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == q["id"])
    {
        if truthy(&p["quoted"]) || truthy(&p["quote"]) && p["quote"] != "{}" {
            return false;
        }
        if p["kind"] == "image" {
            continue;
        }
        let words = own(p);
        if p["kind"] != "text"
            || quoted_text(words).unwrap_or(true)
            || !named(words).is_ok_and(|ns| ns.is_empty())
            || LIMITED.is_match(words)
            || asked_mark(words).is_some()
            || asked_answer(words).is_some()
        {
            return false;
        }
        wrong |= words.contains('错') || words.contains("不对");
    }
    wrong
}

pub(crate) fn bind(ocr: &mut PageOcr, q: &Value, plan: &mut Value) -> Vec<String> {
    let mut notes = crate::planning::requests::bind(q, plan);
    notes.extend(complete(q, plan, |_, bytes| {
        review::inspect(ocr, bytes).ok().flatten()
    }));
    notes
}

fn complete(
    q: &Value,
    plan: &mut Value,
    mut inspect: impl FnMut(&Value, &[u8]) -> Option<Review>,
) -> Vec<String> {
    let mut notes = Vec::new();
    if !general(q, plan) {
        return notes;
    }
    let own: HashSet<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] == "student" && p["question_id"] == q["id"] && p["kind"] == "image")
        .filter_map(|p| p["id"].as_i64())
        .collect();
    let mut tasks = items(&plan["tasks"]).to_vec();
    let mut seen = HashSet::new();
    let catalog = items(&q["image_catalog"]);
    // Prefer the copy selected in the actual plan, even if it was sent
    // second. Verified copies protect all aliases of the same bytes.
    let linked = selected(&tasks);
    let mut pages: Vec<_> = catalog
        .iter()
        .filter(|p| p["id"].as_i64().is_some_and(|id| own.contains(&id)))
        .collect();
    let verified = |p: &Value| {
        materials::page_grade(q, p).is_some_and(|g| {
            truthy(&g["original_review"])
                || items(&g["materials"])
                    .iter()
                    .any(|m| m["verified_wrong"].is_array())
        })
    };
    let assigned = |p: &Value| {
        p["image_number"]
            .as_i64()
            .is_some_and(|i| linked.contains(&i))
    };
    pages.sort_by_key(|p| (!verified(p), !assigned(p)));
    let mut hashes = HashSet::new();
    for page in pages {
        let (Some(id), Some(image)) = (page["id"].as_i64(), page["image_number"].as_i64()) else {
            continue;
        };
        let text = s(&page["text"]);
        if page["question_id"] != q["id"]
            || page["role"] != "student"
            || page["kind"] != "image"
            || image < 1
            || truthy(&page["crop_source_id"])
            || truthy(&page["quoted"])
            || writing_page(page)
            || ["参考答案", "答案解析", "【答案】", "【解析】"]
                .iter()
                .any(|t| text.contains(t))
            || !["阅读理解", "语法填空", "七选五"]
                .iter()
                .any(|t| text.contains(t))
            || items(&plan["context_plan"]["coverage"]).iter().any(|c| {
                c["image"] == image
                    && (c["skipped"] == true || s(&c["note"]).contains("重复") || s(&c["note"]).contains("重发"))
            })
            || !seen.insert(id)
            || catalog
                .iter()
                .any(|p| p["image_number"] == image && p["id"] != id)
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(s(&page["image_path"])) else {
            continue;
        };
        let digest = Sha256::digest(&bytes);
        if !hashes.insert(digest)
            || verified(page)
            || !photo::paper_marks(&format!("{digest:x}")).is_empty()
            || catalog
                .iter()
                .any(|crop| crop["crop_source_id"] == id && assigned(crop))
        {
            continue;
        }
        let grade = materials::page_grade(q, page);
        let Some(mut review) = inspect(page, &bytes) else {
            continue;
        };
        if !text.contains(review.kind) {
            continue;
        }
        if let Some(g) = grade {
            let sets: Vec<_> = items(&g["materials"])
                .iter()
                .filter(|m| m["type"] == review.kind)
                .collect();
            if sets.len() > 1 {
                continue;
            }
            if let Some(m) = sets.first() {
                review.numbers.retain(|n| {
                    !items(&m["items"]).iter().any(|it| {
                        (it["number"] == *n || s(&it["number"]) == n.to_string())
                            && (truthy(&it["verified"]) || truthy(&it["paired_mark_verified"]))
                    })
                });
            }
        }
        if let Some(note) = merge(&mut tasks, image, review, grade.is_none()) {
            notes.push(note);
        }
    }
    if !notes.is_empty() {
        plan["needs_answer"] = true.into();
        plan["type"] = tasks[0]["type"].clone();
        plan["targets"] = tasks
            .iter()
            .map(|t| s(&t["targets"]))
            .collect::<Vec<_>>()
            .join("；")
            .into();
        plan["tasks"] = tasks.into();
        let mut sources = items(&plan["context_plan"]["source_question_ids"]).to_vec();
        if !sources.contains(&q["id"]) {
            sources.push(q["id"].clone());
        }
        plan["context_plan"]["source_question_ids"] = sources.into();
    }
    notes
}

fn merge(tasks: &mut Vec<Value>, image: i64, review: Review, ungraded: bool) -> Option<String> {
    let Review { kind, mut numbers } = review;
    let full = numbers.is_empty();
    if full && !ungraded {
        return None;
    }
    let mut matches = Vec::new();
    for (i, t) in tasks.iter().enumerate().filter(|(_, t)| t["type"] == kind) {
        let pictures = items(&t["images"]);
        if !pictures.is_empty() && !pictures.iter().any(|p| p == image) {
            continue;
        }
        if full {
            return None;
        }
        let mut existing = named(s(&t["targets"])).ok()?;
        existing.extend(nums(&t["local_review"]));
        numbers.retain(|n| !existing.contains(n));
        if pictures.len() == 1 {
            matches.push(i)
        } else if existing.is_empty() {
            return None;
        }
    }
    if !full && numbers.is_empty() || matches.len() > 1 {
        return None;
    }
    let target = if full {
        "全部".to_owned()
    } else {
        targets(&numbers)
    };
    let why = if full {
        "本页未完成批改，独立核对每道题，讲解学生错题，不确定原选时不要臆测。".to_owned()
    } else {
        format!(
            "原图第{target}题有需要核实的笔迹。将这些题一并逐题讲解，按题面和原文独立判断，不把笔迹当作答案或断定学生选错。"
        )
    };
    if let [i] = matches.as_slice() {
        let task = &mut tasks[*i];
        let mut all = named(s(&task["targets"])).ok()?;
        if !all.is_empty() {
            all.extend(&numbers);
            task["targets"] = targets(&all).into();
        }
        numbers.extend(nums(&task["local_review"]));
        task["focus"] = format!("{} {why}", s(&task["focus"])).trim().into();
        task["local_review"] = json!(numbers);
    } else {
        tasks.push(json!({"type":kind,"images":[image],"targets":target,"focus":why,"local_review":numbers}));
    }
    Some(format!(
        "按原图位置补充核对图 {image} 的{kind}任务，目标 {target}"
    ))
}

#[cfg(test)]
mod tests;
