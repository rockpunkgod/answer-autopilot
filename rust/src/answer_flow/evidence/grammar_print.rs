//! Use the same printed boundaries when drafting and when checking the answer.
use super::*;
use std::collections::BTreeMap;

pub fn task_grammar_evidence(
    q: &Value,
    catalog: &Value,
    images: &Value,
    numbers: &BTreeSet<String>,
    material: &str,
) -> Value {
    let mut out = grammar_blank_evidence(catalog, &q["cleaned_images"], images, numbers, material);
    let selected = set(images);
    // Draft construction already scopes grading to the task. Review starts
    // from the complete ticket. Apply the same material selector to both.
    let scoped;
    let q = if list(&q["grading"]["images"]).iter().any(|page| {
        list(&page["materials"])
            .iter()
            .filter(|m| m["type"] == "语法填空")
            .nth(1)
            .is_some()
    }) {
        let task = json!({"type":"语法填空","images":images,"material":material,
            "targets":numbers.iter().map(String::as_str).collect::<Vec<_>>().join(",")});
        scoped = json!({"id":q["id"],"grading":task_grading(q,&task)});
        &scoped
    } else {
        q
    };
    let mut observed = BTreeMap::<String, Vec<(&Value, &Value)>>::new();
    for page in list(catalog).iter().filter(|p| {
        p["image_number"]
            .as_i64()
            .is_some_and(|n| selected.contains(&n))
    }) {
        let Some(grade) = crate::materials::page_grade(q, page) else {
            continue;
        };
        for section in list(&grade["materials"])
            .iter()
            .filter(|m| m["type"] == "语法填空")
        {
            if crate::planning::different_section(material, s(section, "material")) {
                continue;
            }
            for row in list(&section["items"]) {
                let n = string_number(&row["number"]);
                if numbers.contains(&n) {
                    observed
                        .entry(n)
                        .or_default()
                        .push((&page["image_number"], &row["print_anchor"]));
                }
            }
        }
    }
    for (n, rows) in observed {
        // Multiple materials or photographs with the same number need a distinct binding.
        let [(image, location)] = rows.as_slice() else {
            continue;
        };
        if truthy(&out[&n]["verified"])
            || (!out[&n]["image"].is_null() && **image != out[&n]["image"])
            || !matches!(s(location, "source"), "hint" | "article" | "detached")
            || s(location, "before").is_empty()
            || s(location, "after").is_empty()
        {
            continue;
        }
        // Never project the grade, handwritten fill or correction into a first answer.
        out[n] = json!({"image":image,"before":location["before"],"after":location["after"],
            "hint":s(location,"hint"),"row_source":location["source"],"corroborated":true});
    }
    out
}
