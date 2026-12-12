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

fn previous<'a>(
    q: &'a Value,
    photos: &[Value],
    page: &Value,
    material: &Value,
    n: u32,
) -> Option<(i64, &'a Value)> {
    let id = page["image_number"].as_i64()?.checked_sub(1)?;
    let prev = photos.iter().find(|p| {
        p["image_number"].as_i64() == Some(id)
            && p["question_id"] == page["question_id"]
            && p["id"] != page["id"]
            && !truthy(&p["crop_source_id"])
            && (!truthy(&page["image_path"]) || p["image_path"] != page["image_path"])
    })?;
    let other = materials::page_grade(q, prev)?;
    let mut matches = items(&other["materials"]).iter().filter(|m| {
        m["type"] == "阅读理解" && items(&m["items"]).iter().any(|i| number(i) == Some(n))
    });
    let section = matches.next()?;
    (matches.next().is_none()
        && !crate::planning::passage_labels_differ(
            s(&section["material"]),
            s(&material["material"]),
        )
        && overlap(prev, page))
    .then_some((id, section))
}

fn same_section(
    t: &Value,
    grade: &Value,
    material: &Value,
    previous: Option<(i64, &Value)>,
    in_section: &BTreeSet<u32>,
    ns: &BTreeSet<u32>,
) -> bool {
    let title = s(&t["material"]);
    let name = s(&material["material"]);
    if crate::planning::passage_labels_differ(title, name) {
        return false;
    }
    let matches = |m: &Value| {
        photo::same_label(title, s(&m["material"]))
            || items(&m["aliases"])
                .iter()
                .filter_map(Value::as_str)
                .any(|a| !a.is_empty() && title.to_lowercase().contains(&a.to_lowercase()))
    };
    if matches(material) {
        return true;
    }
    // Tasks can reference either part of a continued passage while using
    // the other part's title. The caller has checked the page intersection.
    if let Some((_, earlier)) = previous
        && matches(earlier)
        && !items(&grade["materials"])
            .iter()
            .any(|m| m != material && m["type"] == "阅读理解" && matches(m))
    {
        return true;
    }
    if crate::planning::different_section(title, name) {
        return false;
    }
    let mut others = items(&grade["materials"])
        .iter()
        .filter(|m| *m != material && m["type"] == "阅读理解")
        .peekable();
    if ns.is_empty() {
        return others.peek().is_none();
    }
    !ns.is_disjoint(in_section)
        && !others.any(|other| {
            matches(other)
                || items(&other["items"])
                    .iter()
                    .filter_map(number)
                    .any(|k| ns.contains(&k))
        })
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
                let Some(id) = page["image_number"].as_i64() else {
                    continue;
                };
                let previous = previous(q, photos, page, material, n);
                let mut images = BTreeSet::from([id]);
                if let Some((prev, _)) = previous {
                    images.insert(prev);
                }
                let mut matching = vec![];
                let mut covered = None;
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
                    if !same_section(t, grade, material, previous, &in_section, &ns) {
                        continue;
                    }
                    if ns.contains(&n) || ns.is_empty() && s(&t["targets"]).contains(['全', '整'])
                    {
                        covered = Some(index);
                        break;
                    }
                    if !ns.is_empty() {
                        matching.push((index, ns));
                    }
                }
                if let Some(index) = covered {
                    let task = &mut tasks[index];
                    let mut refs = selected(std::slice::from_ref(task));
                    if !images.is_subset(&refs) {
                        refs.extend(images);
                        task["images"] = json!(refs);
                        changed = true;
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fs_vision_050_a_whole_passage_does_not_cover_another_on_the_same_page() {
        let page =
            json!({"question_id":1,"id":11,"kind":"image","role":"student","image_number":3});
        let mut q = json!({"id":1,"parts":[page],"grading":{"images":[{"status":"GRADED","message_id":11,"materials":[
            {"type":"阅读理解","material":"A篇","items":[{"number":17,"mark":"对"}]},
            {"type":"阅读理解","material":"B篇","items":[{"number":18,"mark":"对","margin_correction":true}]}
        ]}]}});
        for target in ["全篇", "全部可见题", "18"] {
            let mut tasks =
                vec![json!({"type":"阅读理解","images":[3],"targets":target,"material":"A篇"})];
            assert!(bind(&q, std::slice::from_ref(&page), &mut tasks));
            assert_eq!(tasks.len(), 2);
            assert_eq!(tasks[0]["targets"], target);
            assert_eq!(tasks[1]["material"], "B篇");
            assert_eq!(tasks[1]["targets"], "18");
            assert!(!bind(&q, std::slice::from_ref(&page), &mut tasks));
        }
        let mut tasks =
            vec![json!({"type":"阅读理解","images":[3],"targets":"全篇","material":"B篇"})];
        assert!(!bind(&q, std::slice::from_ref(&page), &mut tasks));
        q["grading"]["images"][0]["materials"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        q["grading"]["images"][0]["materials"][0]["material"] = json!("B：森林");
        for name in ["A：海洋", "A: Ocean", "Passage A", "【A】"] {
            let mut task =
                vec![json!({"type":"阅读理解","images":[3],"targets":"全篇","material":name})];
            assert!(bind(&q, std::slice::from_ref(&page), &mut task), "{name}");
            assert_eq!(task[1]["targets"], "18");
        }
        q["reading"] = json!({"skip":[18]});
        assert!(!bind(&q, &[page], &mut vec![]));
    }
}
