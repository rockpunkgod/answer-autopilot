use super::{
    reading::WRITING,
    writing::{OBJECTIVE, current_photos, writing_intent},
    *,
};
use crate::intake_text::{question_numbers, quoted_text};
use regex::Regex;
use std::{collections::HashSet, path::Path, sync::LazyLock};
#[cfg(all(windows, feature = "native-ocr"))]
pub(crate) mod local_choice;
#[cfg(all(windows, feature = "native-ocr"))]
pub(crate) mod local_sentence;
static EXERCISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"语法填空|完形|七选五|阅读理解|阅读下面").unwrap()
});
static BLANK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[（(]\s*\d{1,3}\s*[)）]|\b\d{1,3}\s*[.．]\s*_|_{3,}").unwrap());
static OPTIONS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-D])\s*[.．、]").unwrap());
static PRINT_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
static ASK_ANSWER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:为什么|为啥|为何)\s*(?:要|应该|应当)?\s*(?:填入?|选(?:择)?|是)\s*[:：‘“"']?\s*([A-Za-z]+(?:[-'’][A-Za-z]+)*(?:[ \t]+[A-Za-z]+(?:[-'’][A-Za-z]+)*)*)"#).unwrap()
});
static ASK_MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(划(?:了|过)?线|画(?:了|过)?线|下划线|圈(?:了|出|出来|起来|住)?|打(?:了)?点|点(?:了)?点|星(?:标|号)|打(?:了)?星|标(?:了|出|记|出来)?|打(?:了)?记号)(?:的|过的|着的)(?:这|那|几|些|道|个|小|一)*(?:题|空|[，,。？！?!]|$)").unwrap()
});
pub(crate) fn asked_answer(words: &str) -> Option<&str> {
    ASK_ANSWER.captures(words)?.get(1).map(|v| v.as_str())
}
pub(crate) fn asked_mark(words: &str) -> Option<&'static str> {
    let m = ASK_MARK.captures(words)?;
    if words[..m.get(1)?.start()].ends_with(['未','没','不']) { return None; }
    let action = &m[1];
    Some(if action.contains('线') { "划线" } else if action.contains('圈') { "圈出" }
        else if action.contains('点') { "打点" } else if action.contains('星') { "星标" } else { "全部" })
}
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"参考答案|正确答案|答案[:：与]|【答案】|【解析】|解析[:：]|答案解析").unwrap()
});
static KNOWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:答案|标答|解析)(?:上|里)?\s*(?:说|写的是|是|为|选|填|[:：])\s*[A-Za-z0-9]|",
        r"(?:对过|核对过|看过|看了)(?:参考|正确)?(?:答案|解析)|(?:这是|附上)(?:参考|正确)?答案|(?:答案|解析)(?:在|写的|给的)|",
        r"(?:都|全)(?:是)?正确|(?:做|答|选|填)对的|",
        r"(?:都|全)(?:做|答|选|填)?对|(?:做|答|选|填)对了|错了|做错|不对|应该(?:是|选|填)\s*[A-Za-z0-9]"
    )).unwrap()
});
static UNKNOWN_RESULT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"对不对|是否|是不是|有没有|不知道|不确定|没(?:有)?(?:对|看)过?|(?:对了?|错了?|正确)(?:吗|没)").unwrap()
});
static METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"注意事项|注意(?:什么|哪些|哪几)|(?:什么|哪些).{0,5}注意|(?:怎么|怎样|如何)(?:入手|下手|着手|跳读|定位)|",
        r"(?:怎么|怎样|如何)(?:去|来)?(?:用|运用|使用).{0,12}(?:法|跳读|定位)|",
        r"(?:法|跳读|定位).{0,6}(?:怎么|怎样|如何)(?:去|来)?(?:用|做|读)|",
        r"(?:什么|哪些|请教|想问|讲讲|讲一下|说说).{0,6}(?:方法|做法|技巧|思路)"
    )).unwrap()
});
static METHOD_ACTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:怎么|怎样|如何)[^。！？?!\n]{0,10}(?:用|找|读|判断|定位|看出|区分)").unwrap()
});
static METHOD_OBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"跳读|定位|态度词|转折词|首段|尾段|首尾段|段首句|主旨|关键词|题干|同源替换|题文同序|名词定出处").unwrap()
});
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[?？]|怎么|怎样|如何|为什么|为啥|是不是|对吗").unwrap()
});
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
/// A page with questions to answer on it, not only a passage.
/// Blanks to fill, options to choose from, or a run of question numbers.
pub(crate) fn to_do(p: &Value) -> bool {
    let text = s(&p["text"]);
    BLANK.is_match(text) || numbered_text(text, 1, 5) || option_rows(text)
}
pub(crate) fn exercise(p: &Value) -> bool {
    let text = s(&p["text"]);
    EXERCISE.is_match(text) || BLANK.is_match(text) || numbered_text(text, 1, 3) || option_rows(text)
}
fn option_rows(text: &str) -> bool {
    OPTIONS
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
fn numbered_text(text: &str, first: u32, length: usize) -> bool {
    let mut previous = None;
    let mut run = 0;
    for m in PRINT_NUMBER.find_iter(text) {
        // Exclude years and word-internal digits. OCR also emits bare inline blank numbers.
        let n = m.as_str().parse::<u32>().ok().filter(|n| (first..=999).contains(n));
        let n = n.filter(|_| !text[..m.start()].ends_with(|c: char| c.is_ascii_alphanumeric())
            && !text[m.end()..].starts_with(|c: char| c.is_ascii_alphanumeric()));
        if let Some(n) = n {
            run = if previous == Some(n - 1) { run + 1 } else { 1 };
            if run == length { return true; }
        } else {
            run = 0;
        }
        previous = n;
    }
    false
}
pub(crate) fn objective_override(text: &str) -> bool {
    // Exam reading starts at 21. Short low-numbered lists are common in writing prompts.
    numbered_text(text, 21, 3) || numbered_text(text, 1, 5) || option_rows(text)
}
pub(crate) fn writing_page(p: &Value) -> bool {
    let text = s(&p["text"]);
    WRITING.is_match(text) && !objective_override(text)
}
fn objective_for_grading(p: &Value) -> bool {
    OBJECTIVE.is_match(s(&p["text"])) || !writing_page(p)
}
fn words(q: &Value, own: bool) -> WorkResult<Vec<&str>> {
    let mut out = vec![];
    for p in items(&q["parts"]) {
        if p["kind"] == "text" && (!own || p["role"] == "student") {
            let text = if own {
                p["student_text"].as_str().unwrap_or_else(|| s(&p["text"]))
            } else {
                s(&p["text"])
            };
            if !quoted_text(text)? {
                out.push(text);
            }
        }
    }
    Ok(out)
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
    let messages = words(q, true)?;
    let own = messages.join("\n");
    let r = &q["reading"];
    if !items(&r["explain"]).is_empty() || !question_numbers(&own)?.is_empty() {
        return Ok(false);
    }
    let knows = own
        .split(['，', ',', '。', '？', '?', '！', '!', '\n'])
        .any(|clause| KNOWS.is_match(clause) && !UNKNOWN_RESULT.is_match(clause));
    if truthy(&r["knows_result"])
        || truthy(&r["writing"])
        || truthy(&r["asks_meaning"])
        || knows
        || MEANING.is_match(&own)
        || WRITING.is_match(&own)
        || METHOD.is_match(&own)
        || messages.iter().any(|text| asked_mark(text).is_some() || asked_answer(text).is_some())
        || messages.iter().any(|text| {
            METHOD_ACTION.is_match(text) || QUESTION.is_match(text) && METHOD_OBJECT.is_match(text)
        })
        || stated_answer(&own)
    {
        return Ok(false);
    }
    if photos.iter().any(|p| !objective_for_grading(p) || KEY.is_match(s(&p["text"])))
        || !photos.iter().any(|p| exercise(p))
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
    let objective = |p: &&Value| objective_for_grading(p);
    let request = writing::words(q);
    let needs_ink_read = asked_mark(&request).is_some() || asked_answer(&request).is_some();
    let mut photos = if pending_writing || writing_intent(q) {
        if OBJECTIVE.is_match(&request) || needs_ink_read {
            current_photos(q).into_iter().filter(objective).collect()
        } else if !pending_writing && !WRITING.is_match(&request) {
            current_photos(q).into_iter().filter(objective).filter(|p| exercise(p)).collect()
        } else {
            Vec::new()
        }
    } else {
        catalog.iter().filter(objective).collect::<Vec<_>>()
    };
    if truthy(&q["marking_check"]) {
        photos = catalog
            .iter()
            .filter(|p| p["question_id"] == id && p["role"] != "context")
            .filter(objective)
            .collect();
    } else {
        let r = &q["reading"];
        let skip = truthy(&q["resend"])
            || if truthy(r) {
                truthy(&r["explain"]) && !truthy(&r["find_wrong"])
            } else {
                !question_numbers(&words(q, false)?.join(" "))?.is_empty()
            };
        if skip {
            #[cfg(all(windows, feature = "native-ocr"))]
            if needs_ink_read && !pending_writing
                && let [page] = photos.as_slice()
                && local_choice::can_explain(q, id, page, ink)
            {
                event(
                    store.connection(), &iso(), "INFO",
                    "已在本机核对指定选择题原文、题干和四个选项，未发现彩笔，无需另行批改", row,
                )?;
                return Ok(Vec::new());
            }
            photos.retain(|p| {
                p["question_id"] == id
                    && (needs_ink_read || p["image_path"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && ink(Path::new(s)) == Some(true)))
            });
            if !photos.is_empty() {
                event(
                    store.connection(),
                    &iso(),
                    "INFO",
                    &format!(
                        "按本次提问看图读题号及笔迹（{} 张）",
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
    fn fs_ticket_050_objective_footer() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":1});
        let texts = [
            "A small bird 56 lived near a pond. At dawn 57 it called. Later 58 it flew.\n写作（两节）",
            "A. collect B. balance C. stretch D. borrow\n写作 请拟一封邮件",
            "应用文写作。内容包括：1. 提出邀请；2. 安排活动；3. 说明时间。\nDear Pat, ______\nYours,\nA friend",
            "读后续写\nParagraph 1: ______\nParagraph 2: ______",
            "Dear Robin,\nWe planted a garden by the lake.\nYours,\nA friend",
            "1 ___ 2 ___ 3 ___ 4 ___ 5 ___ 6 ___\n写作",
        ];
        let pages: Vec<_> = texts.iter().enumerate().map(|(i,t)| json!({
            "id":i+1,"question_id":1,"image_number":i+1,"kind":"image","role":"student","text":t,"image_path":"fixture"
        })).collect();
        for text in ["写作：56 miles, 58 minutes", "写作：20 21 22", "第1题 写作：1 2 3 4",
            "写作：A. apple A. apricot B. berry"] {
            assert!(writing_page(&json!({"text":text})), "{text}");
        }
        for text in ["写作：21 22 23", "写作：1 2 3 4 5", "写作\nB. blue\nC. gray\nD. green"] {
            assert!(!writing_page(&json!({"text":text})), "{text}");
        }
        for (page, writing) in pages.iter().zip([false,false,true,true,true,false]) {
            let only_page = json!({"id":1,"parts":[page],"image_catalog":[page]});
            assert_eq!(writing_page(page), writing, "{}", page["text"]);
            assert_eq!(writing_intent(&only_page), writing, "{}", page["text"]);
        }
        #[cfg(all(windows, feature = "native-ocr"))]
        {
            let pending = crate::worker::process::essays::unassigned_writing_pages(&pages, &HashSet::new());
            assert_eq!(pending, [&pages[2], &pages[3], &pages[4]]);
        }
        let mixed = json!({"id":1,"parts":pages,"image_catalog":pages});
        let selected = grading_photos(&store,&row,&mixed,false,&mut |_| Some(false)).unwrap();
        assert_eq!(selected, [pages[0].clone(),pages[1].clone(),pages[5].clone()]);
        let mut q=json!({"id":1,"parts":pages,"image_catalog":pages,"reading":{"explain":[59]}});
        q["parts"].as_array_mut().unwrap().push(json!({"role":"student","kind":"text","text":"请讲我画线的几题"}));
        for gate in [false,true] {
            q["marking_check"]=gate.into();
            let selected=grading_photos(&store,&row,&q,false,&mut |_|Some(false)).unwrap();
            assert_eq!(selected.iter().map(|p|p["id"].as_u64().unwrap()).collect::<Vec<_>>(),[1,2,6]);
        }
        let mut titled = pages[1].clone();
        titled["text"] = "完形填空\nThe bridge opened in spring.\n写作（两节）".into();
        let dir = tempfile::tempdir().unwrap();
        let mut st = Settings::load(dir.path());
        st.values["ungraded_reply"] = true.into();
        for (page, grade) in [(&titled, true), (&pages[2], false)] {
            let mut q = json!({"id":1,"parts":[page],"image_catalog":[page],"intent":{"category":1}});
            assert!(writing_intent(&q));
            let selected = grading_photos(&store, &row, &q, false, &mut |_| Some(false)).unwrap();
            assert_eq!(selected.contains(page), grade, "{}", page["text"]);
            q["reading"] = json!({"writing":false});
            assert_eq!(marking_check(&store, &st, &row, &q, &mut |_| Some(false)).unwrap(), grade, "{}", page["text"]);
        }
    }

    #[test]
    fn fs_ticket_042_method_gate() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = Settings::load(dir.path());
        st.values["ungraded_reply"] = true.into();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":1});
        for reading in [
            Value::Null,
            json!({"knows_result":false,"asks_meaning":false}),
        ] {
            for (words, should_check) in [
                ("这一组我已经全做对了。", false),
                ("练习里的三小题都对。", false),
                ("快速跳读有哪些注意事项？", false),
                ("这里如何用定位法？", false),
                ("这段应该怎么下手？", false),
                ("能讲讲这类题的解题思路吗？", false),
                ("怎样在这则短文里用跳读找到线索？", false),
                ("这一处是态度词吗？", false),
                ("为什么这里的转折词很关键", false),
                ("由首段直接读到尾段对吗", false),
                ("我试着从首段读到尾段。\n这样对吗", false),
                ("如何在作者举例之后判断语气", false),
                ("我把转折词抄在本上了。", true),
                ("帮我看看这篇", true),
                ("讲一下这篇", true),
                ("这篇怎么做", true),
                ("想请老师看看这一页。", true),
                ("我还没有对答案，能帮忙看看吗？", true),
                ("我这题做对了吗？", true),
                ("这道题的答案选哪个？", true),
                ("能帮我看看正确选项吗？", true),
                ("参考答案是D，想听原因。", false),
            ] {
                let q = json!({"intent":{"category":1},"reading":reading,"parts":[
                    {"kind":"image","role":"student","image_path":"synthetic.jpg","text":"阅读理解"},
                    {"kind":"text","role":"student","text":words}]});
                assert_eq!(
                    marking_check(&store, &st, &row, &q, &mut |_| Some(false)).unwrap(),
                    should_check,
                    "{words}"
                );
            }
        }
    }

    #[test]
    fn fs_ticket_015_stated_answer_skips_the_marking_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = Settings::load(dir.path());
        st.values["ungraded_reply"] = true.into();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let row = json!({"id":2,"group_name":"测试","student":"同学甲","updated_at":1.0});
        let photo = json!({"id":3,"question_id":2,"kind":"image","role":"student",
            "image_number":1,"image_path":"page.jpg",
            "text":"4. What can be the most suitable title for the text?\nA. A long road.\nB. A new start.\nC. A hope for others.\nD. The first one."});
        let gate = |words: &str| {
            let q = json!({"id":2,"intent":{"category":1},"parts":[photo.clone(),
                {"id":4,"question_id":2,"kind":"text","role":"student","text":words}],
                "reading":{"explain":[],"knows_result":false,"writing":false,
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
            "老师，第4题讲一下",
            "老师看看第四题",
            "第4题我选了C",
            "为什么第4题我选C但不知道对不对？",
        ] {
            assert!(!gate(words), "{words}");
        }
        for words in [
            "老师为什么要选择这个选项？",
            "为什么这道题要填空？",
            "为什么选不出来？",
            "我选C不是很确定，老师帮我看看。",
        ] {
            assert!(gate(words), "{words}");
        }
    }

    #[test]
    fn fs_ticket_097_context_only_page_cannot_expand_the_marking_check() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let student = json!({"question_id":1,"id":3,"kind":"image","role":"student","text":"21. Read\n22. Find\n23. Choose"});
        let context = json!({"question_id":1,"id":5,"kind":"image","role":"context","text":"21. Read\n22. Find\n23. Choose"});
        let q = json!({"id":1,"parts":[student,context],"marking_check":true,"image_catalog":[student,context]});
        let selected =
            grading_photos(&store, &json!({"id":1}), &q, false, &mut |_| panic!()).unwrap();
        assert_eq!(selected, [student]);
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
