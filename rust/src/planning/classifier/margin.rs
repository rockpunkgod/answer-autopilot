//! On an unscoped set of photographs a marked reading row can be absent from
//! the model plan even when another subject on the same ticket has known errors.
use super::*;

fn number(item: &Value) -> Option<u32> {
    match &item["number"] {
        Value::String(n) => n.trim().parse().ok(),
        n => n.as_u64()?.try_into().ok(),
    }
}

fn overlap(a: &Value, b: &Value) -> bool {
    // A long literal run, in addition to the same stem number, ties two photos
    // of a continued passage together. The same number alone is insufficient.
    const RUN: usize = 44;
    let letters = |p: &Value| {
        s(&p["text"])
            .bytes()
            .filter(u8::is_ascii_alphabetic)
            .map(|b| b.to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let left = letters(a);
    let right = letters(b);
    let hits = left.windows(RUN).collect::<HashSet<_>>();
    right.windows(RUN).any(|chunk| hits.contains(chunk))
}

fn pages(q: &Value, photos: &[Value], page: &Value, n: u32) -> BTreeSet<i64> {
    let Some(id) = page["image_number"].as_i64() else {
        return BTreeSet::new();
    };
    let mut used = BTreeSet::from([id]);
    if let Some(prev) = photos.iter().find(|p| {
        p["image_number"].as_i64() == id.checked_sub(1)
            && p["question_id"] == page["question_id"]
            && p["id"] != page["id"]
            && !truthy(&p["crop_source_id"])
            && (!truthy(&page["image_path"]) || p["image_path"] != page["image_path"])
    }) && let Some(other) = materials::page_grade(q, prev)
        && items(&other["materials"]).iter().any(|m| {
            m["type"] == "阅读理解" && items(&m["items"]).iter().any(|i| number(i) == Some(n))
        })
        && overlap(prev, page)
    {
        used.insert(id - 1);
    }
    used
}

pub(super) fn bind(q: &Value, photos: &[Value], tasks: &mut Vec<Value>) -> bool {
    let request = &q["reading"];
    if !unscoped_photo_request(q)
        || truthy(&request["writing"])
        || truthy(&request["skip"])
        || truthy(&request["scoped_skip"]["numbers"])
        || truthy(&request["explain"])
        || truthy(&q["intent"]["requested_material"])
        || items(&q["parts"]).iter().any(|p| {
            (p["role"].is_null() || p["role"] == "student")
                && (p["question_id"].is_null() || p["question_id"] == q["id"])
                && (truthy(&p["quoted"])
                    || (p["kind"] != "image"
                        && !own(p).trim().is_empty()
                        && (p["kind"] != "text" || request["find_wrong"] != true)))
        })
    {
        return false;
    }
    let mut changed = false;
    for page in photos
        .iter()
        .filter(|p| p["question_id"] == q["id"] && !truthy(&p["crop_source_id"]))
    {
        let Some(grade) = materials::page_grade(q, page) else {
            continue;
        };
        if truthy(&grade["original_review"]) {
            continue;
        }
        for material in items(&grade["materials"])
            .iter()
            .filter(|m| m["type"] == "阅读理解" && !m["verified_wrong"].is_array())
        {
            let in_section = items(&material["items"])
                .iter()
                .filter_map(number)
                .collect::<BTreeSet<_>>();
            for row in items(&material["items"])
                .iter()
                .filter(|r| r["margin_correction"] == true)
            {
                let Some(n) = number(row) else { continue };
                let images = pages(q, photos, page, n);
                if images.is_empty() {
                    continue;
                }
                let mut matching = vec![];
                let mut covered = false;
                for (index, t) in tasks.iter().enumerate().filter(|(_, t)| {
                    t["type"] == "阅读理解"
                        && items(&t["images"])
                            .iter()
                            .filter_map(Value::as_i64)
                            .any(|i| images.contains(&i))
                }) {
                    let Some(ns) = named(s(&t["targets"])).ok() else {
                        continue;
                    };
                    if ns.contains(&n) || ns.is_empty() && s(&t["targets"]).contains(['全', '整'])
                    {
                        covered = true;
                        break;
                    }
                    if !ns.is_disjoint(&in_section)
                        && !items(&grade["materials"]).iter().any(|other| {
                            other != material
                                && other["type"] == "阅读理解"
                                && items(&other["items"])
                                    .iter()
                                    .filter_map(number)
                                    .any(|k| ns.contains(&k))
                        })
                    {
                        matching.push((index, ns));
                    }
                }
                if covered {
                    continue;
                }
                let note = format!(
                    "第{n}题题号旁有斜划和另写的笔迹，请结合本篇原文独立比较选项并讲解。不要据此断言原选、正误或答案。"
                );
                if let [(idx, ns)] = matching.as_mut_slice() {
                    ns.insert(n);
                    let t = &mut tasks[*idx];
                    t["targets"] = targets(ns).into();
                    let mut refs = selected(std::slice::from_ref(t));
                    refs.extend(images);
                    t["images"] = json!(refs);
                    t["focus"] = format!("{} {note}", s(&t["focus"])).into();
                } else {
                    tasks.push(json!({"type":"阅读理解","material":material["material"],"targets":n.to_string(),"images":images,"focus":note}));
                }
                changed = true;
            }
        }
    }
    changed
}
