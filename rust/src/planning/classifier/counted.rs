//! A counted request can precede the photos. The count is a cross-check,
//! never evidence that an uncertain answer is wrong.
use super::*;
use crate::intake_text::teacher_reminder;

fn requested(q: &Value) -> Option<usize> {
    static COUNT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:老师|您好|你好|请|麻烦|能不能|可以|帮我|帮忙|帮|给我|看一?下|看看|看|讲一?下|讲讲|讲解|讲|分析一?下)*",
            r"[这那]?([两二俩三四五六七八九2-9])(?:道|个)?(?:小)?题(?:目)?(?:可以吗|吗|谢谢|谢谢您|老师|辛苦了)*$"
        )).unwrap()
    });
    let mut count = None;
    for part in items(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "text" && p["role"] == "student" && p["question_id"] == q["id"])
    {
        let words = own(part);
        if teacher_reminder(words) || words.trim().is_empty() {
            continue;
        }
        if count.is_some() || truthy(&part["quoted"]) || quoted_text(words).ok()? {
            return None;
        }
        let text: String = words
            .chars()
            .filter(|c| !c.is_whitespace() && !"，,。！？!?".contains(*c))
            .collect();
        let n = COUNT.captures(&text)?.get(1)?.as_str();
        count = Some(match n {
            "两" | "俩" => 2,
            _ => n.parse().ok().or_else(|| {
                "零一二三四五六七八九"
                    .chars()
                    .position(|c| n.starts_with(c))
            })?,
        });
    }
    count
}

pub(super) fn missing(
    q: &Value,
    tasks: &[Value],
    photos: &[Value],
    read_margin: impl FnOnce(&Value) -> Option<BTreeSet<u32>>,
) -> Option<Value> {
    let read = &q["reading"];
    if truthy(&read["writing"])
        || truthy(&read["explain"])
        || truthy(&read["skip"])
        || tasks.is_empty()
        || tasks.len() + 1 != photos.len()
        || requested(q)? != photos.len()
    {
        return None;
    }
    let mut covered = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for t in tasks {
        let [image] = items(&t["images"]) else {
            return None;
        };
        let n = s(&t["targets"]).trim().parse::<u32>().ok()?;
        if t["type"] != "阅读理解" || !covered.insert(image.as_i64()?) || !numbers.insert(n) {
            return None;
        }
    }
    let mut unused = photos.iter().filter(|p| {
        !p["image_number"]
            .as_i64()
            .is_some_and(|i| covered.contains(&i))
    });
    let page = unused.next()?;
    if unused.next().is_some()
        || truthy(&page["crop_source_id"])
        || photos.iter().any(|p| {
            p["id"] != page["id"]
                && p["image_path"].is_string()
                && p["image_path"] == page["image_path"]
        })
    {
        return None;
    }
    let grade = materials::page_grade(q, page)?;
    let [material] = items(&grade["materials"]) else {
        return None;
    };
    if material["type"] != "阅读理解" || grade["red_marks"] != 0 {
        return None;
    }
    let mut candidates = items(&material["items"])
        .iter()
        .filter(|i| i["original_uncertain"] == true);
    let item = candidates.next()?;
    let n = s(&item["number"]).parse::<u32>().ok()?;
    if candidates.next().is_some()
        || item["mark"] != "未批改"
        || numbers.contains(&n)
        || read_margin(page)? != BTreeSet::from([n])
    {
        return None;
    }
    Some(
        json!({"type":"阅读理解","material":material["material"],"targets":n.to_string(),
        "images":[page["image_number"]],"focus":format!("只讲第{n}题，结合原文比较选项。原选未确认，不推断学生选了什么。")}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_068_counted_reading_requires_independent_row_evidence() {
        let pages = [
            json!({"id":10,"question_id":7,"image_number":1,"kind":"image","role":"student"}),
            json!({"id":11,"question_id":7,"image_number":2,"kind":"image","role":"student"}),
        ];
        let mut q = json!({"id":7,"reading":{"find_wrong":true,"skip":[],"explain":[]},
            "parts":[{"kind":"text","role":"student","question_id":7,"text":"麻烦帮看这两道题，谢谢！"},
                     pages[0],pages[1],{"kind":"text","role":"student","question_id":7,"text":"@老师"}],
            "grading":{"images":[{"message_id":11,"status":"GRADED","red_marks":0,
                "materials":[{"type":"阅读理解","material":"B","items":[
                    {"number":"11","mark":"未批改","student":"D"},
                    {"number":"12","mark":"未批改","student":"?","original_uncertain":true}]}]}]}});
        let original = json!({"type":"阅读理解","images":[1],"targets":"19","material":"C"});
        let recover = |q: &Value, rows: &[u32]| {
            missing(q, std::slice::from_ref(&original), &pages, |p| {
                assert_eq!(p["id"], 11);
                Some(rows.iter().copied().collect())
            })
        };
        let extra = recover(&q, &[12]).unwrap();
        assert_eq!(extra["images"], json!([2]));
        assert_eq!(extra["targets"], "12");
        assert_eq!(extra["material"], "B");
        assert!(missing(&q, &[original.clone(), extra], &pages, |_| panic!()).is_none());
        for rows in [&[][..], &[11], &[11, 12]] {
            assert!(recover(&q, rows).is_none());
        }
        for text in ["帮我看看", "只看第19题", "另外两道不用讲", "老师讲这三道题"]
        {
            q["parts"][0]["text"] = text.into();
            assert!(recover(&q, &[12]).is_none());
        }
        q["parts"][0]["text"] = "请帮我看一下这2道题".into();
        q["reading"]["find_wrong"] = false.into();
        assert!(recover(&q, &[12]).is_some());
        q["reading"]["skip"] = json!([12]);
        assert!(recover(&q, &[12]).is_none());
        q["reading"]["skip"] = json!([]);
        q["grading"]["images"][0]["materials"][0]["items"][1]["original_uncertain"] = false.into();
        assert!(recover(&q, &[12]).is_none());
    }
}
