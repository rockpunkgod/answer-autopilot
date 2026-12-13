//! 单张原图上的句法点问。数字只在已核实的原句内作数量理解。
use super::*;
use answer_vision::{
    detector::{PageOcr, Row},
    ink, paper, photos,
};

pub(crate) struct Request {
    phrase: String,
    component: String,
    full: bool,
}

pub(crate) fn request(q: &Value, page: &Value) -> Option<Request> {
    static ASK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:老师[，,]?\s*)?(?:请问\s*)?(?:([1-9][0-9]{0,2})[ \t]*([a-zA-Z]{3,24})|",
            r"([a-zA-Z]{3,20}(?:[ \t]+[a-zA-Z]{2,20}){1,3}))\s*",
            r"[这那](?:一)?(?:个)?句(?:话|子)?的?(主语|谓语(?:动词)?|宾语|主干|句子结构)",
            r"(?:是啥|是什么|在哪(?:里)?|是哪(?:个|部分)|是什么词)(?:呢|呀|啊)?[?？。]?$"
        ))
        .unwrap()
    });
    static FULL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:老师[，,]?)?(?:请)?(?:帮我)?分析(?:一下|下)?[这那](?:一)?(?:个)?句(?:话|子)[。?？]?$"
    ).unwrap()
    });
    let reading = &q["reading"];
    let id = q["id"].as_i64().filter(|v| *v > 0)?;
    let parts = items(&q["parts"]);
    if !(2..=3).contains(&parts.len())
        || q["intent"]["category"] != 1
        || page["question_id"] != id
        || page["image_number"] != 1
        || items(&q["image_catalog"]).len() != 1
        || s(&page["image_path"]).is_empty()
        || [
            "grading",
            "context_plan",
            "marking_check",
            "resend",
            "_writing_pending",
            "missing_originals",
            "writing_recheck_photos",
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
            "asks_meaning",
            "material_study_only",
            "resend",
            "confirms",
            "scoped_skip",
            "part_roles",
        ]
        .iter()
        .any(|k| truthy(&reading[*k]))
        || writing_intent(q)
    {
        return None;
    }
    let mut ids = HashSet::new();
    let (mut image, mut full, mut asked) = (false, false, None);
    for p in parts {
        if p["role"] != "student"
            || p["question_id"] != id
            || !ids.insert(p["id"].as_i64().filter(|n| *n > 0)?)
            || truthy(&p["quoted"])
            || truthy(&p["quote"]) && p["quote"] != "{}"
        {
            return None;
        }
        let words = s(&p["text"]).trim();
        match s(&p["kind"]) {
            "image"
                if !image
                    && p["id"] == page["id"]
                    && p["image_path"] == page["image_path"]
                    && p["text"] == page["text"] =>
            {
                image = true
            }
            "text"
                if !quoted_text(words).ok()?
                    && p["student_text"].as_str().is_none_or(|t| t.trim() == words) =>
            {
                if !full && FULL.is_match(words) {
                    full = true;
                } else if asked.is_none() {
                    asked = Some(ASK.captures(words)?);
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if !image {
        return None;
    }
    let ask = asked?;
    let number = ask
        .get(1)
        .map(|n| n.as_str().parse::<u32>())
        .transpose()
        .ok()?;
    for k in ["candidates", "explain"] {
        if truthy(&reading[k]) && number.is_none_or(|n| reading[k] != json!([n])) {
            return None;
        }
    }
    let phrase = if let Some(n) = number {
        format!("{n} {}", &ask[2])
    } else {
        compact(&ask[3])
    };
    Some(Request {
        phrase,
        component: ask[4].to_owned(),
        full,
    })
}

fn compact(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Require a whole, unique phrase inside a complete declarative sentence.
// A printed exercise number, option label or an incomplete line is insufficient.
fn sentence(text: &str, phrase: &str) -> Option<String> {
    let text = compact(text);
    let lower = text.to_ascii_lowercase();
    let word = phrase.to_ascii_lowercase();
    let mut hits = lower.match_indices(&word).filter(|(i, _)| {
        !lower[..*i].ends_with(|c: char| c.is_ascii_alphanumeric())
            && !lower[*i + word.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
    });
    let (i, _) = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    let start = text[..i].rfind(['.', '?', '!']).map_or(0, |p| p + 1);
    let lead = text[start..i].trim_start();
    let (_, rest) = text[i..].split_once('.')?;
    let end = text.len() - rest.len();
    let line = text[start..end].trim_start();
    let last = line
        .strip_suffix('.')?
        .split_whitespace()
        .last()?
        .trim_end_matches(')');
    if last.len() < 2
        || !last.bytes().all(|b| b.is_ascii_alphabetic())
        || matches!(
            last.to_ascii_lowercase().as_str(),
            "mr" | "mrs"
                | "ms"
                | "dr"
                | "prof"
                | "st"
                | "jr"
                | "sr"
                | "etc"
                | "vs"
                | "no"
                | "inc"
                | "fig"
                | "vol"
                | "dept"
        )
        || (!rest.is_empty()
            && (!rest.starts_with(' ')
                || rest
                    .trim_start()
                    .starts_with(|c: char| c.is_ascii_lowercase())))
        || !lead.starts_with(|c: char| c.is_ascii_uppercase())
        || lead.trim().len() < 2
        || matches!(
            lead.split_whitespace()
                .last()?
                .to_ascii_lowercase()
                .as_str(),
            "question" | "item" | "exercise" | "section" | "no"
        )
        || !lead.ends_with(' ')
        || !(6..=70).contains(&line.split_whitespace().count())
        || !line[..line.len() - 1]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ,-'’)".contains(c))
        || text[i + word.len()..end].split_whitespace().count() < 3
    {
        return None;
    }
    Some(line.to_owned())
}

// Standard boxes keep the ends of long lines. A tighter crop can recover
// a space inside the closing list phrase, but cannot change any other word.
fn agree(
    raw: &str,
    phrase: &str,
    reads: [String; 2],
    tight: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let line = sentence(&reads[0], phrase)?;
    if line.contains(')') || line != sentence(&reads[1], phrase)? {
        return None;
    }
    if line == raw {
        return Some(line);
    }
    let prefix = line
        .strip_suffix(" and soon.")
        .or_else(|| line.strip_suffix(" and so on."))?;
    let rest = raw.strip_prefix(prefix)?.replace(' ', "");
    if !matches!(rest.as_str(), "andon)." | "andsoon)." | "andsoon.") {
        return None;
    }
    let (before, last) = prefix.rsplit_once(", ")?;
    let noun = before.split_whitespace().last()?;
    if noun.len() < 3 || last.len() < 4 {
        return None;
    }
    let narrow = sentence(&tight()?, phrase)?;
    (narrow == format!("{prefix} and so on.")).then_some(narrow)
}

// Re-read *only* the disputed row. Its tighter box must cover the same
// words at the same location. Never replace a line above it, where a tight
// crop can clip the final letter. agree() checks the entire result again.
fn list_row(mut rows: Vec<Row>, tight: &[Row], width: u32) -> Option<String> {
    let mut hits = rows
        .iter_mut()
        .filter(|(_, s, _)| s.contains(" and soon.") || s.contains(" and so on."));
    let (area, text, _) = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    let mut matched = tight.iter().filter(|(r, s, c)| {
        let overlap = r[2].min(area[2]) - r[0].max(area[0]);
        let middle = (r[1] + r[3]) / 2;
        *c >= 0.90
            && (area[1]..area[3]).contains(&middle)
            && overlap * 5 >= (area[2] - area[0]).max(r[2] - r[0]) * 4
            && s.contains(" and so on.")
    });
    let (_, line, _) = matched.next()?;
    if matched.next().is_some() {
        return None;
    }
    let (pre, _) = line.split_once(" and so on.")?;
    let (_, post) = text
        .split_once(" and soon.")
        .or_else(|| text.split_once(" and so on."))?;
    *text = format!("{pre} and so on.{post}");
    Some(paper::paper_text(&rows, width))
}

fn make_plan(q: &Value, page: &Value, asked: Request, line: String) -> Value {
    let subject = asked.component;
    let target = if asked.full {
        format!("{subject}和整句结构")
    } else {
        subject.clone()
    };
    let hint = if asked.phrase.starts_with(|c: char| c.is_ascii_digit()) {
        "开头的数字表示原句中的数量，不能当作题号。"
    } else {
        ""
    };
    let scope = if asked.full {
        "再分析整句的主干和修饰关系。"
    } else {
        "结合原句说明判断依据。"
    };
    let focus = format!(
        "同学点名的短语是 {}。{hint}仅分析已核实的原句「{line}」，整页识别与此处不一致时以这句为准。先直接指出{subject}，{scope}不讲旁边的习题或批改标记。",
        asked.phrase
    );
    json!({"needs_answer":true,"type":"其他英语问题","targets":target,
      "tasks":[{"type":"其他英语问题","material":line,"images":[page["image_number"]],"targets":target,"focus":focus}],
      "context_missing":false,"reason":"学生点名的原句已由本机双尺度复读核实",
      "context_plan":{"scope":"specific","source_question_ids":[q["id"]],"coverage":[]}})
}

pub(crate) fn plan(q: &Value, page: &Value, asked: Request, ocr: &mut PageOcr) -> Option<Value> {
    let raw = sentence(s(&page["text"]), &asked.phrase)?;
    let bytes = std::fs::read(s(&page["image_path"])).ok()?;
    if paper::original_text_from_bytes(ocr, &bytes).ok()? != s(&page["text"]) {
        return None;
    }
    let image = photos::thumbnail(&photos::decode(&bytes).ok()?, 2200);
    let side = image.width().max(image.height());
    let smaller = side * 4 / 5;
    if smaller < 256 || image.width().min(image.height()).saturating_mul(8) < side {
        return None;
    }
    let mask = ink::detect(&image).ok()?.mask;
    let print = ink::print_layer(&image, &mask).ok()?;
    let (_, upright) = ocr.upright(&print).ok()?;
    let rows = ocr.rows(&upright, true, false).ok()?;
    let small = photos::thumbnail(&upright, smaller);
    let views = [
        paper::paper_text(&rows, upright.width()),
        paper::paper_text(&ocr.rows(&small, true, false).ok()?, small.width()),
    ];
    let line = agree(&raw, &asked.phrase, views, || {
        list_row(rows, &ocr.rows(&upright, true, true).ok()?, upright.width())
    })?;
    Some(make_plan(q, page, asked, line))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const LINE: &str = "The 46 writers working in three towns include leading experts in poetry, local history and so on.";
    fn fixture() -> Value {
        let page = json!({"id":101,"question_id":9,"image_number":1,"kind":"image","role":"student","image_path":"fixture.png","text":format!("A short introduction.\n{LINE}\n12. What was the topic?")});
        json!({"id":9,"intent":{"category":1},"marking_check":false,
          "reading":{"candidates":[46],"explain":[46]},"image_catalog":[page],
          "parts":[page,{"id":102,"question_id":9,"kind":"text","role":"student","text":"老师46 writers那句话的谓语是啥"},
            {"id":103,"question_id":9,"kind":"text","role":"student","text":"帮我分析一下这个句子"}]})
    }
    fn simulate(q: &Value) -> Option<Value> {
        let page = &q["image_catalog"][0];
        let ask = request(q, page)?;
        let raw = sentence(s(&page["text"]), &ask.phrase)?;
        let line = agree(
            &raw,
            &ask.phrase,
            [LINE.into(), LINE.replace("experts in", "experts\nin")],
            || panic!("extra crop on an exact print"),
        )?;
        Some(make_plan(q, page, ask, line))
    }

    pub(crate) fn example() -> (Value, Value) {
        let q = fixture();
        let mut plan = simulate(&q).unwrap();
        assert!(crate::planning::requests::bind(&q, &mut plan).is_empty());
        (q, plan)
    }

    #[test]
    fn fs_ticket_106_named_quantity_and_followup_are_one_grammar_request() {
        let (mut q, plan) = example();
        let tasks = items(&plan["tasks"]);
        assert_eq!(tasks.len(), 1);
        assert_eq!(plan["type"], "其他英语问题");
        assert_eq!(tasks[0]["material"], LINE);
        assert_eq!(tasks[0]["targets"], "谓语和整句结构");
        assert_eq!(tasks[0]["images"], json!([1]));
        assert_eq!(plan["context_plan"]["source_question_ids"], json!([9]));
        assert_eq!(q["reading"]["explain"], json!([46]));
        assert!(!s(&plan["targets"]).chars().any(|c| c.is_ascii_digit()));
        assert!(s(&tasks[0]["focus"]).contains("修饰关系"));
        let mut prompt = String::new();
        crate::brain::turns::instructions(
            &mut prompt,
            &q,
            &tasks[0],
            s(&tasks[0]["type"]),
            s(&tasks[0]["targets"]),
            1,
            1,
            false,
        );
        assert!(
            prompt.contains(LINE)
                && prompt.contains("谓语和整句结构")
                && !prompt.contains("第46题")
        );
        q["parts"].as_array_mut().unwrap().pop();
        q["parts"][1]["text"] = "请问46writers这句的主语在哪里？".into();
        assert_eq!(simulate(&q).unwrap()["targets"], "主语");
        q["reading"] = json!({});
        q["parts"][1]["text"] = "leading experts这句话的主干是什么？".into();
        assert_eq!(simulate(&q).unwrap()["tasks"][0]["targets"], "主干");
        q["parts"].as_array_mut().unwrap().reverse();
        assert!(simulate(&q).is_some());
    }

    #[test]
    fn fs_ticket_107_mixed_quoted_or_unbound_questions_keep_the_normal_route() {
        for (pointer, value) in [
            ("/intent/category", json!(2)),
            (
                "/intent/requested_material",
                json!({"source_question_id":6}),
            ),
            ("/reading/find_wrong", json!(true)),
            ("/reading/writing", json!(true)),
            ("/reading/candidates", json!([46, 47])),
            ("/reading/skip", json!([46])),
            ("/reading/part_roles", json!({"101":{"writing":true}})),
            ("/_writing_pending", json!(true)),
            ("/marking_check", json!(true)),
            ("/resend", json!(true)),
            ("/missing_originals", json!([101])),
            ("/context_plan", json!({"remaining_makeup":true})),
            ("/grading", json!({"status":"GRADED"})),
            ("/parts/0/role", json!("context")),
            ("/parts/2/role", json!("self")),
            ("/parts/0/question_id", json!(8)),
            ("/parts/1/id", json!(101)),
            ("/parts/0/text", json!("changed")),
            ("/parts/0/image_path", json!("other.png")),
            ("/parts/1/quoted", json!({"text":"other"})),
            ("/parts/2/quote", json!("quoted")),
            ("/parts/1/student_text", json!("第46题讲一下")),
            ("/parts/1/text", json!("第46题 writers那句话的谓语是什么")),
            ("/parts/2/text", json!("再看看我画线的地方对不对")),
            ("/parts/2/text", json!("分析第12题")),
            (
                "/parts/1/text",
                json!("46 writers那句话的谓语是啥，顺便讲下作文"),
            ),
            ("/image_catalog/0/image_number", json!(2)),
            ("/image_catalog/0/question_id", json!(91)),
        ] {
            let mut q = fixture();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            q.pointer_mut(parent).unwrap()[key] = value;
            assert!(simulate(&q).is_none(), "{pointer}");
        }
        let mut q = fixture();
        let extra = q["image_catalog"][0].clone();
        q["image_catalog"].as_array_mut().unwrap().push(extra);
        assert!(simulate(&q).is_none());
        let mut q = fixture();
        q["parts"][0]["image_path"] = "".into();
        q["image_catalog"][0]["image_path"] = "".into();
        assert!(simulate(&q).is_none());
    }

    #[test]
    fn fs_vision_067_sentence_anchor_and_predicate_must_be_unique_and_stable() {
        for page in [
            LINE.replace("46", "146"),
            LINE.replace("46 writers", "46. writers"),
            LINE.replace("The ", "Question "),
            format!("{LINE} {LINE}"),
            LINE.trim_end_matches('.').to_owned(),
            LINE.replace("The ", ""),
            LINE.replace("include", "____"),
            LINE.replace("writers", "writersclub"),
            LINE.replace("The ", "the "),
            LINE.replace("on.", "on..."),
            "The 46 writers in the U.S. include several poets.".into(),
            "The 46 writers who paid 25.50 dollars met this week.".into(),
            "The 46 writers in the room include Dr. Jones and his friends.".into(),
            "The 46 writers working in four towns. include several poets.".into(),
        ] {
            assert!(sentence(&page, "46 writers").is_none(), "{page}");
        }
        for changed in [
            LINE.replace("include", "includes"),
            LINE.replace("include", "exclude"),
            LINE.replace("include", "do not include"),
            LINE.replace("working", "worked"),
            LINE.replace("towns", "houses"),
            LINE.replace("46", "48"),
        ] {
            for pair in [
                [LINE.to_owned(), changed.clone()],
                [changed.clone(), changed.clone()],
            ] {
                assert!(
                    agree(LINE, "46 writers", pair, || None).is_none(),
                    "{changed}"
                );
            }
        }
    }

    #[test]
    fn fs_vision_068_ink_damaged_list_tail_requires_a_tighter_independent_read() {
        let raw = LINE.replace(" and so on.", "andon).");
        let print = LINE.replace("so on", "soon");
        let check = |crop: Option<String>| {
            agree(&raw, "46 writers", [print.clone(), print.clone()], || crop)
        };
        assert_eq!(check(Some(LINE.to_owned())), Some(LINE.to_owned()));
        assert!(check(None).is_none());
        assert!(check(Some(print.clone())).is_none());
        assert!(check(Some(LINE.replace("history", "science"))).is_none());
        assert!(check(Some(LINE.replace("include", "exclude"))).is_none());
        let rows = vec![([0, 0, 500, 20], print.clone(), 0.98)];
        for (rect, c, expected) in [
            ([4, 3, 499, 19], 0.99, true),
            ([4, 28, 499, 47], 0.99, false),
            ([300, 3, 499, 19], 0.99, false),
            ([4, 3, 499, 19], 0.65, false),
        ] {
            let row = (rect, LINE.into(), c);
            assert_eq!(
                check(list_row(rows.clone(), std::slice::from_ref(&row), 500)).is_some(),
                expected
            );
            assert!(list_row(rows.clone(), &[row.clone(), row], 500).is_none());
        }
        assert!(
            agree(
                &raw.replace("include", "includes"),
                "46 writers",
                [print.clone(), print],
                || Some(LINE.to_owned())
            )
            .is_none()
        );
    }
}
