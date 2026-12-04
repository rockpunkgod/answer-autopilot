use super::{
    reading::WRITING,
    writing::{OBJECTIVE, current_photos, writing_intent},
    *,
};
use crate::intake_text::{question_numbers, quoted_text};
use regex::Regex;
use std::{collections::HashSet, path::Path, sync::LazyLock};
static EXERCISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"语法填空|完形|七选五|阅读理解|阅读下面|[（(]\s*\d{1,3}\s*[)）]|\b\d{1,3}\s*[.．]\s*_|_{3,}").unwrap()
});
static OPTIONS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-D])\s*[.．、]").unwrap());
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"参考答案|正确答案|答案[:：与]|【答案】|【解析】|解析[:：]|答案解析").unwrap()
});
static KNOWS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"答案|正确|解析|错了|做错|不对|应该(?:是|选|填)|标答").unwrap());
/// The student already states which choice or fill is right, e.g. “为什么第四题要选C不选A”.
static STATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"为(?:什么|啥|何)(?P<lead>[^。？?！!]{0,12}?)(?:选\s*[A-Ga-g](?:[^A-Za-z]|$)|填\s*[A-Za-z]+(?:[^A-Za-z]|$))|",
        r"选\s*[A-Ga-g]\s*(?:而|却)?\s*不(?:是|选|能选)\s*[A-Ga-g](?:[^A-Za-z]|$)"
    ))
        .unwrap()
});
fn stated_answer(words: &str) -> bool {
    STATED.captures_iter(words).any(|c| {
        c.name("lead").is_none_or(|lead| {
            let lead = lead.as_str().trim_end();
            !lead.contains('我')
                || ["要", "该", "应当", "得", "不能"]
                    .iter()
                    .any(|suffix| lead.ends_with(suffix))
        })
    })
}
static MEANING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"什么意思|怎么翻译|翻译|单词|短语|词组|读音|发音").unwrap());
fn exercise(p: &Value) -> bool {
    let text = s(&p["text"]);
    EXERCISE.is_match(text)
        || OPTIONS
            .captures_iter(text)
            .filter(|m| {
                let start = m.get(0).unwrap().start();
                start == 0 || !text.as_bytes()[start - 1].is_ascii_alphabetic()
            })
            .map(|m| m[1].as_bytes()[0])
            .collect::<HashSet<_>>()
            .len()
            >= 3
}
fn words(q: &Value, own: bool) -> WorkResult<String> {
    let mut out = vec![];
    for p in items(&q["parts"]) {
        if p["kind"] == "text" && (!own || p["role"] != "context") && !quoted_text(s(&p["text"]))? {
            out.push(s(&p["text"]));
        }
    }
    Ok(out.join(" "))
}
pub fn marking_check(
    store: &Store,
    st: &Settings,
    row: &Value,
    q: &Value,
    ink: &mut impl FnMut(&Path) -> Option<bool>,
) -> WorkResult<bool> {
    let cfg = &st.values;
    if !truthy(&cfg["u2_enabled"])
        || !truthy(&cfg["ungraded_reply"])
        || (s(&cfg["ungraded_text"]).trim().is_empty()
            && s(&cfg["marks_confirm_text"]).trim().is_empty())
        || q["intent"]["category"] != 1
        || truthy(&q["resend"])
        || store
            .get(&format!("marks_confirmed:{}", qid(row)?))?
            .as_ref()
            .is_some_and(truthy)
    {
        return Ok(false);
    }
    let photos = items(&q["parts"])
        .iter()
        .filter(|p| p["kind"] == "image" && p["role"] != "context")
        .collect::<Vec<_>>();
    if photos.is_empty() || writing_intent(q) {
        return Ok(false);
    }
    let own = words(q, true)?;
    let r = &q["reading"];
    let settled = if truthy(r) {
        truthy(&r["knows_result"]) || truthy(&r["writing"]) || truthy(&r["asks_meaning"])
    } else {
        KNOWS.is_match(&own) || MEANING.is_match(&own) || WRITING.is_match(&own)
    };
    if settled || stated_answer(&own) {
        return Ok(false);
    }
    if photos.iter().any(|p| {
        let t = s(&p["text"]);
        WRITING.is_match(t) && !OBJECTIVE.is_match(t) || KEY.is_match(t)
    }) || !photos.iter().any(|p| exercise(p))
    {
        return Ok(false);
    }
    Ok(photos.iter().all(|p| {
        p["image_path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|s| ink(Path::new(s)))
            == Some(false)
    }))
}
/// Return the exact photo subset used for U2, including named questions that carry coloured ink.
pub fn grading_photos(
    store: &Store,
    row: &Value,
    q: &Value,
    pending_writing: bool,
    ink: &mut impl FnMut(&Path) -> Option<bool>,
) -> WorkResult<Vec<Value>> {
    let id = qid(row)?;
    if q["intent"]["requested_material"]["source_question_id"].is_i64() {
        // The current message supplies only text in response to an invitation. Old
        // pages can provide vocabulary context, but must not be re-graded as new work.
        return Ok(Vec::new());
    }
    let catalog = items(&q["image_catalog"]);
    let objective = |p: &&Value| {
        let t = s(&p["text"]);
        !WRITING.is_match(t) || OBJECTIVE.is_match(t)
    };
    let mut photos = if pending_writing || writing_intent(q) {
        if OBJECTIVE.is_match(&writing::words(q)) {
            current_photos(q).into_iter().filter(objective).collect()
        } else {
            Vec::new()
        }
    } else {
        catalog.iter().filter(objective).collect::<Vec<_>>()
    };
    if truthy(&q["marking_check"]) {
        photos = catalog.iter().filter(|p| p["question_id"] == id).collect();
    } else {
        let r = &q["reading"];
        let skip = truthy(&q["resend"])
            || if truthy(r) {
                truthy(&r["explain"]) && !truthy(&r["find_wrong"])
            } else {
                !question_numbers(&words(q, false)?)?.is_empty()
            };
        if skip {
            photos.retain(|p| {
                p["question_id"] == id
                    && p["image_path"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && ink(Path::new(s)) == Some(true))
            });
            if !photos.is_empty() {
                event(
                    store.connection(),
                    &iso(),
                    "INFO",
                    &format!(
                        "学生点了题号，照片上有批改笔迹，仍看图读订正（{} 张）",
                        photos.len()
                    ),
                    row,
                )?;
            }
        }
    }
    Ok(photos.into_iter().cloned().collect())
}
pub fn settle(store: &Store, st: &Settings, row: &Value, grading: &Value) -> WorkResult<bool> {
    let photos = items(&grading["images"]);
    if photos.is_empty()
        || photos
            .iter()
            .any(|p| p["status"] != "GRADED" || p["red_marks"].as_i64().unwrap_or(0) > 0)
    {
        return Ok(false);
    }
    let marked = photos.iter().any(|p| truthy(&p["has_unassigned_marks"]))
        || photos
            .iter()
            .flat_map(|p| items(&p["materials"]))
            .flat_map(|m| items(&m["items"]))
            .any(|i| matches!(s(&i["mark"]), "对" | "错" | "看不清"));
    let (kind, key, note) = if marked {
        (
            "确认批改",
            "marks_confirm_text",
            "看到了批改或改写痕迹，先确认改后的答案",
        )
    } else {
        ("请先批改", "ungraded_text", "没有批改也没给答案")
    };
    let text = s(&st.values[key]).trim();
    if text.is_empty() {
        return Ok(false);
    }
    if store.connection().execute("UPDATE questions SET status='ANSWERED',kind=?,answer=?,answer_messages=NULL,summary='',check_note=?,plan='[]',ack_state='SKIPPED' WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![kind,text,note,qid(row)?,row["updated_at"].as_f64()])?!=0{
        let why=if marked{"有批改或改写痕迹，先确认改后的答案"}else{"没有批改、也没给答案，直接回复"};
        event(store.connection(),&iso(),"INFO",&format!("{}：{} 的题{why}“{text}”",s(&row["group_name"]),s(&row["student"])),row)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_015_stated_answer_skips_the_marking_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let st = Settings::load(dir.path());
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":2,"group_name":"测试","student":"同学甲","updated_at":1.0});
        let photo = json!({"id":3,"question_id":2,"kind":"image","role":"student",
            "image_number":1,"image_path":"page.jpg",
            "text":"4. What can be the most suitable title for the text?\nA. A long road.\nB. A new start.\nC. A hope for others.\nD. The first one."});
        let gate = |words: &str| {
            let q = json!({"id":2,"intent":{"category":1},"parts":[photo.clone(),
                {"id":4,"question_id":2,"kind":"text","role":"student","text":words}],
                "reading":{"explain":[4],"knows_result":false,"writing":false,
                    "asks_meaning":false,"find_wrong":false}});
            marking_check(&store, &st, &row, &q, &mut |_| Some(false)).unwrap()
        };
        for words in [
            "老师，为什么第四题要选C不选A，好像A是主要出现的吧。",
            "第4题为啥选C",
            "第4题是选C而不是A吗",
            "第58题为什么填was noted",
            "老师，为什么我第四题要选C？",
            "老师第4题为什么不选A",
        ] {
            assert!(!gate(words), "{words}");
        }
        for words in [
            "老师，第4题讲一下",
            "老师看看第四题",
            "第4题我选了C",
            "老师为什么要选择这个选项？",
            "为什么这道题要填空？",
            "为什么选不出来？",
            "我选C不是很确定，老师帮我看看。",
            "为什么第4题我选C但不知道对不对？",
        ] {
            assert!(gate(words), "{words}");
        }
    }

    #[test]
    fn fs_ticket_010_requested_text_does_not_grade_historical_exam_pages() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":2});
        let mut q = json!({"id":2,"intent":{"category":3},"image_catalog":[
            {"question_id":1,"image_path":"fixture.jpg","text":"阅读理解"}
        ]});
        let mut ink = |_: &Path| unreachable!("no ink scan for a text continuation");
        assert_eq!(
            grading_photos(&store, &row, &q, false, &mut ink)
                .unwrap()
                .len(),
            1
        );
        q["intent"]["requested_material"] = json!({"source_question_id":1});
        assert!(
            grading_photos(&store, &row, &q, false, &mut ink)
                .unwrap()
                .is_empty()
        );
    }
}
