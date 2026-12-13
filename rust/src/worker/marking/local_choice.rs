//! 唯一的指定选择题只需解释选项。题号、题面、原话、笔迹任一不确定，沿用原批改路径。
use super::*;
use crate::worker::search_native::provider::projection;

fn english(text: &str, minimum: usize) -> bool {
    text.starts_with(|c: char| c.is_ascii_uppercase())
        && text
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c.is_whitespace() || ".,?!'-’".contains(c))
        && !text.contains("..")
        && text
            .split_ascii_whitespace()
            .filter(|t| t.chars().any(|c| c.is_ascii_alphabetic()))
            .count()
            >= minimum
}

pub(crate) fn single(text: &str) -> Option<Value> {
    // The provider's parser also enforces ordered, complete labels. Do not
    // infer completeness from the number of labels or a fuzzy passage hit.
    static LABEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b[A-G][.、．:：)]").unwrap());
    if PRINT_NUMBER.find_iter(text).count() != 1 || LABEL.find_iter(text).count() != 4 {
        return None;
    }
    let page = projection::structure(text);
    let [question] = items(&page["questions"]) else {
        return None;
    };
    let passage = s(&page["passage"]);
    let stem = s(&question["stem"]);
    if page["text_structure_complete"] != true
        || question["option_order"] != json!(["A", "B", "C", "D"])
        || !english(passage, 35)
        || !passage.ends_with(['.', '!', '?'])
        || !english(stem, 5)
        || !stem.ends_with('?')
        || stem.matches('?').count() != 1
    {
        return None;
    }
    let mut seen = HashSet::new();
    for letter in ["A", "B", "C", "D"] {
        let value = s(&question["options"][letter]);
        if !english(value, 2)
            || value.bytes().filter(u8::is_ascii_alphabetic).count() < 4
            || !value.ends_with('.')
            || value.matches('.').count() != 1
            || !seen.insert(value.split_whitespace().collect::<Vec<_>>())
        {
            return None;
        }
    }
    Some(page)
}

pub(super) fn can_explain(
    q: &Value,
    id: i64,
    page: &Value,
    ink: &mut impl FnMut(&Path) -> Option<bool>,
) -> bool {
    static ASK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:老师[，,]?)?(?:请问)?第?([1-9][0-9]{0,2})题[，,]?(?:为什么|为啥|为何)(?:要|应该)?选(?:择)?([A-D])(?:[，,]?(?:而)?不选([A-D]))?[?？。]?$"
    ).unwrap()
    });
    let r = &q["reading"];
    if q["id"] != id
        || q["intent"]["category"] != 1
        || page["question_id"] != id
        || items(&q["image_catalog"]).len() != 1
        || [
            "history",
            "grading",
            "context_plan",
            "resend",
            "_writing_pending",
            "marking_check",
        ]
        .iter()
        .any(|k| truthy(&q[*k]))
        || [
            "requested_material",
            "material_source_question_id",
            "quoted_answer",
        ]
        .iter()
        .any(|k| truthy(&q["intent"][*k]))
        || [
            "skip",
            "ack_only",
            "writing",
            "find_wrong",
            "material_study_only",
            "resend",
            "confirms",
            "scoped_skip",
            "part_roles",
            "asks_meaning",
        ]
        .iter()
        .any(|k| truthy(&r[*k]))
        || writing_intent(q)
    {
        return false;
    }
    let parts = items(&q["parts"]);
    if parts.len() != 2
        || parts.iter().any(|p| {
            p["role"] != "student"
                || p["question_id"] != id
                || p["id"].as_i64().is_none()
                || truthy(&p["quoted"])
                || truthy(&p["quote"]) && p["quote"] != "{}"
        })
    {
        return false;
    }
    let Some(image) = parts.iter().find(|p| p["kind"] == "image") else {
        return false;
    };
    let Some(message) = parts.iter().find(|p| p["kind"] == "text") else {
        return false;
    };
    let raw = s(&message["text"]);
    let path = s(&page["image_path"]);
    if image["id"] != page["id"]
        || image["id"] == message["id"]
        || path.is_empty()
        || image["image_path"] != path
        || image["text"] != page["text"]
        || message["student_text"]
            .as_str()
            .is_some_and(|own| own.trim() != raw.trim())
        || quoted_text(raw).unwrap_or(true)
    {
        return false;
    }
    let words = raw.split_whitespace().collect::<String>();
    let Some(captures) = ASK.captures(&words) else {
        return false;
    };
    let number = &captures[1];
    let Ok(n) = number.parse::<u32>() else {
        return false;
    };
    if captures
        .get(3)
        .is_some_and(|other| other.as_str() == &captures[2])
        || r["explain"] != json!([n])
        || r["candidates"] != r["explain"]
        || !question_numbers(raw).is_ok_and(|ns| ns.len() == 1 && ns.contains(&n))
    {
        return false;
    }
    single(s(&page["text"])).is_some_and(|p| p["questions"][0]["number"] == number)
        && ink(Path::new(path)) == Some(false)
}

#[cfg(test)]
pub(crate) const SHEET: &str = "Each winter the village library welcomed local children to read every evening. Their teacher asked each child to bring a book to share. The children loved exchanging stories and decided to open a reading club at the library.\n4. Why did the children start the club?\nA. Find space.\nB. Buy books.\nC. Share stories.\nD. Do homework.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_091_skip_only_verified_single_unmarked_explanation() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let page = json!({"role":"student","kind":"image","id":11,"question_id":7,"image_number":1,"text":SHEET,"image_path":"synthetic.png"});
        let request = json!({"role":"student","kind":"text","id":12,"question_id":7,"text":"第4题为什么选C不选A？"});
        let q = json!({"id":7,"parts":[page,request],"image_catalog":[page],"intent":{"category":1},
           "reading":{"find_wrong":false,"explain":[4],"candidates":[4]}});
        let selected = |ticket: &Value, pending, marks| {
            grading_photos(&store, &json!({"id":7}), ticket, pending, &mut |_| marks).unwrap()
        };
        assert!(crate::choice_location::decision(&q).unwrap().is_none());
        assert!(selected(&q, false, Some(false)).is_empty());
        let mut plan = json!({"tasks":[{"type":"阅读理解","targets":"4","images":[1]}]});
        crate::planning::requests::bind(&q, &mut plan);
        assert_eq!(plan["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(plan["tasks"][0]["targets"], "4");
        assert_eq!(plan["tasks"][0]["images"], json!([1]));
        assert_eq!(q["image_catalog"][0], page);
        assert!(q["grading"].is_null());
        for (pending, marks) in [(true, Some(false)), (false, None), (false, Some(true))] {
            assert_eq!(selected(&q, pending, marks).len(), 1);
        }
        for ask in [
            "为什么选C",
            "第4题为什么选C，顺便看圈出的题",
            "第4题为什么选C，另找错题",
            "第4题为什么选C不选C",
            "第5题为什么选C",
        ] {
            let mut alt = q.clone();
            alt["parts"][1]["text"] = ask.into();
            assert_eq!(selected(&alt, false, Some(false)).len(), 1, "{ask}");
        }
        for changed in [
            SHEET.replace("4.", "5."),
            format!("{}\n4. New question?", SHEET),
            SHEET.replace("D. Do", "Do"),
            SHEET.replace("Find space.", "I do."),
            SHEET.replace("B. Buy", "A. Buy"),
            SHEET.replace("book", "�"),
            SHEET.replace("Share stories.", "Find space."),
            SHEET.replace("4.", "4. Which?\n"),
            SHEET.split_once('\n').unwrap().1.to_owned(),
            format!("A. More reading.\n{SHEET}"),
            format!("{SHEET}\n参考答案 C"),
        ] {
            let mut alt = q.clone();
            assert_ne!(changed, SHEET);
            alt["image_catalog"][0]["text"] = json!(changed);
            alt["parts"][0]["text"] = json!(changed);
            assert_eq!(selected(&alt, false, Some(false)).len(), 1, "{changed}");
        }
        for (path, value) in [
            ("/reading/find_wrong", json!(true)),
            ("/reading/explain", json!([5])),
            ("/reading/candidates", json!([4, 5])),
            ("/intent/category", json!(2)),
            ("/parts/0/role", json!("context")),
            ("/parts/0/id", json!(9)),
        ] {
            let mut alt = q.clone();
            *alt.pointer_mut(path).unwrap() = value;
            assert_eq!(selected(&alt, false, Some(false)).len(), 1, "{path}");
        }
        for key in [
            "history",
            "context_plan",
            "resend",
            "marking_check",
            "grading",
        ] {
            let mut alt = q.clone();
            alt[key] = true.into();
            assert_eq!(selected(&alt, false, Some(false)).len(), 1, "{key}");
        }
        let mut alt = q.clone();
        alt["parts"][1]["role"] = "context".into();
        assert!(!can_explain(&alt, 7, &page, &mut |_| Some(false)));
        assert!(selected(&alt, false, Some(false)).is_empty());
        let mut alt = q.clone();
        alt["parts"][1]["quoted"] = true.into();
        assert_eq!(selected(&alt, false, Some(false)).len(), 1);
        let mut alt = q.clone();
        alt["image_catalog"].as_array_mut().unwrap().push(page);
        assert_eq!(selected(&alt, false, Some(false)).len(), 2);
    }
}
