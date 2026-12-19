use answer_autopilot::{
    brain::turns,
    intake::{StudentMessage, record_student},
    local_intent::{LocalModel, classify},
    store::{Store, rows},
};
use rusqlite::params;
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn fs_read_059_compound_document_card_uses_the_full_filename() {
    use answer_autopilot::cursor::documents;
    use std::{fs, io::Write};

    let root = tempfile::tempdir().unwrap();
    let now = chrono::Local::now();
    let seen = now.timestamp() as f64;
    let dir = root
        .path()
        .join("account/Cache/File")
        .join(now.format("%Y-%m").to_string());
    fs::create_dir_all(&dir).unwrap();
    let mut doc = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    doc.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    doc.write_all(
        br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body><w:p><w:r><w:t>1. The birds </w:t><w:t>___ (fly).</w:t></w:r></w:p>
            <w:p><w:r><w:t>2. We ___ (sing).</w:t></w:r></w:p></w:body></w:document>"#,
    )
    .unwrap();
    let bytes = doc.finish().unwrap().into_inner();
    let label = format!("{}B", bytes.len());
    let card = documents::card(&format!("W 练习.doc.docx\n{label}")).unwrap();
    assert_eq!(card["name"], "练习.doc.docx");
    assert_eq!(
        card["spellings"],
        json!(["练习.doc.docx", "W 练习.doc.docx"])
    );

    // Shorter names must not satisfy this card, even at the same size.
    fs::write(dir.join("练习.doc"), vec![0; bytes.len()]).unwrap();
    fs::write(dir.join("练习.docx"), vec![0; bytes.len()]).unwrap();
    assert!(documents::find(root.path(), &card, seen).is_none());
    let pending = documents::message_text(&card, root.path(), seen);
    let (name, size) = documents::unresolved(&pending).unwrap();
    let retry = documents::card(&format!("{name}\n{size}")).unwrap();
    fs::write(dir.join("练习.doc(1).docx"), bytes).unwrap();
    let expected =
        "（学生发来的文件《练习.doc.docx》的全文）\n1. The birds ___ (fly).\n2. We ___ (sing).";
    for info in [card, retry] {
        let text = documents::message_text(&info, root.path(), seen);
        assert_eq!(text, expected);
        let q = json!({"id":2,"student":"学生甲","image_catalog":[],"parts":[
            {"id":8,"kind":"text","role":"student","text":text},
            {"id":9,"kind":"text","role":"student","text":"@助教老师"}
        ]});
        let material = answer_autopilot::materials::material(&q, None, &json!({})).unwrap();
        assert!(material.contains(expected));
        let words = turns::current_words(&q, &json!({}), &[], false, 1);
        assert!(words.contains(expected));
    }
}

#[test]
fn fs_read_060_document_card_never_substitutes_an_inner_extension() {
    use answer_autopilot::cursor::documents::card;

    for name in [
        "初稿.PDF.修订版.DocX",
        "练习.doc.docx",
        "练习.DOC.DOCX",
        "练习.docx.doc",
        "复习.txt.pdf",
        "提纲.md",
        "旧版.doc",
    ] {
        let info = card(&format!("{name}\n37.8 KB")).unwrap();
        assert_eq!(info["name"], name);
        assert_eq!(info["label"], "37.8KB");
    }
    assert_eq!(card("例题.docx W\n1K").unwrap()["name"], "例题.docx");
    for trailer in ["tmp", "bak", "copy"] {
        assert!(card(&format!("练习.doc.docx {trailer}\n37.8K")).is_none());
    }
    assert!(card("练习.doc.docx.bak\n37.8K").is_none());
    assert!(card("练习.docx\n附件.pdf\n1K").is_none());
    assert!(card("练习.docx\n1K\n2K").is_none());
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_ticket_067_auto_remaining_batch() {
    use answer_autopilot::{
        config::Settings, model_prompts::PlanningOrder, planning::classifier::Planner,
        question_context::before_photo_reviews, worker::makeup,
    };
    use chrono::{DateTime, TimeDelta, Utc};

    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let mut st = Settings::load(dir.path());
    st.values["test_mode"] = false.into();
    st.values["duty_timezone"] = "UTC".into();
    st.values["duty_hours"] = "09:00-17:00".into();
    let at: DateTime<Utc> = "2026-01-08T09:00:00Z".parse().unwrap();
    let db = store.connection();
    db.execute(
        "INSERT INTO groups(name,enabled) VALUES('合成甲群',1),('合成乙群',0)",
        [],
    )
    .unwrap();
    let reading = json!({"find_wrong":true,"explain":[],"writing":false});
    let delivered = json!([
        {"type":"阅读理解","material":"阅读C篇","targets":"28,30,31","images":[1]},
        {"type":"完形填空","material":"合成完形","targets":"41,44","images":[3]}
    ]);
    for (i, case) in [
        "符合",
        "已整批",
        "已补余题",
        "点题号",
        "原话点题",
        "已判错",
        "过期",
        "关群",
        "自身是子单",
        "已有子单",
        "尚未发送",
    ]
    .iter()
    .enumerate()
    {
        let id = i as i64 + 1;
        let group = if *case == "关群" {
            "合成乙群"
        } else {
            "合成甲群"
        };
        let sent = at
            - if *case == "过期" {
                TimeDelta::hours(25)
            } else {
                TimeDelta::minutes(5)
            };
        let mut intent = json!({"reading":reading});
        let mut context = json!({"scope":"specific","catalog_ids":[10*id,10*id+1,10*id+2]});
        let mut grading = Value::Null;
        let mut words = "帮我看看";
        let mut status = "SENT";
        match *case {
            "已整批" => context["scope"] = "all_batch".into(),
            "已补余题" => context["scope"] = "remaining_batch".into(),
            "点题号" => intent["reading"]["explain"] = json!([28]),
            "原话点题" => words = "帮我看看28、30",
            "已判错" => {
                grading =
                    json!({"images":[{"status":"GRADED","materials":[{"verified_wrong":[28]}]}]})
            }
            "自身是子单" => context["photo_makeup_of"] = 99.into(),
            "尚未发送" => status = "ANSWERED",
            _ => {}
        }
        db.execute("INSERT INTO questions(id,group_name,student,status,created_at,sent_at,updated_at,ack_at,kind,plan,context_plan,intent_result,grading)
            VALUES(?,?,'合成学生',?,?,?,?,?,'阅读理解',?,?,?,?)",
            params![id,group,status,sent.to_rfc3339(),sent.to_rfc3339(),1.,42.,delivered.to_string(),context.to_string(),intent.to_string(),grading.to_string()]).unwrap();
        for (offset, kind, text) in [
            (0, "image", "合成卷页甲"),
            (1, "image", "合成卷页乙"),
            (2, "image", "合成完形页"),
            (3, "text", words),
        ] {
            db.execute(
                "INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,seen_at)
                VALUES(?,?,?,'合成学生','left','student',?,?,?)",
                params![10 * id + offset, id, group, kind, text, sent.to_rfc3339()],
            )
            .unwrap();
        }
    }
    db.execute("INSERT INTO questions(group_name,student,status,context_plan) VALUES('合成甲群','合成学生','SKIPPED',?)",
        [json!({"photo_makeup_of":10}).to_string()]).unwrap();
    let scan = |store: &mut Store, when| {
        let tx = store.connection_mut().transaction().unwrap();
        makeup::scan(&tx, &st, when).unwrap();
        tx.commit().unwrap();
    };
    let children = |store: &Store| {
        rows(
            store.connection(),
            "SELECT * FROM questions WHERE json_extract(context_plan,'$.remaining_makeup')=1",
            [],
        )
        .unwrap()
    };
    scan(&mut store, at - TimeDelta::minutes(1));
    assert!(children(&store).is_empty());
    scan(&mut store, at);
    let rows_found = children(&store);
    let [child] = rows_found.as_slice() else {
        panic!("unexpected children: {rows_found:?}")
    };
    assert_eq!(child["group_name"], "合成甲群");
    assert_eq!(child["student"], "合成学生");
    assert_eq!(child["status"], "READY");
    assert_eq!(child["ack_state"], "SENT");
    assert_eq!(child["ack_at"], 42.);
    let id = child["id"].as_i64().unwrap();
    let get = |key: &str| store.get(&format!("{key}:{id}")).unwrap().unwrap();
    assert_eq!(
        get("deadline_from").as_f64().unwrap(),
        at.timestamp() as f64
    );
    let sources = get("photo_sources");
    assert_eq!(sources["source"], 1);
    assert_eq!(sources["words"], json!([13]));
    assert_eq!(sources["images"], json!([10, 11, 12]));
    assert_eq!(sources["background"], false);
    let evidence = before_photo_reviews(&store, child, "合成老师", 1500).unwrap();
    let ctx = evidence.plan;
    let mut reset = child.clone();
    reset["context_plan"] = Value::Null;
    assert_eq!(
        before_photo_reviews(&store, &reset, "合成老师", 1500)
            .unwrap()
            .plan,
        ctx
    );
    assert_eq!(ctx["scope"], "remaining_batch");
    assert_eq!(ctx["photo_makeup_of"], 1);
    assert_eq!(ctx["source_question_ids"], json!([1]));
    assert_eq!(
        ctx["delivered_tasks"],
        json!([
            {"type":"阅读理解","material":"阅读C篇","targets":"28,30,31","page_ids":[10]},
            {"type":"完形填空","material":"合成完形","targets":"41,44","page_ids":[12]}
        ])
    );
    assert_eq!(
        evidence
            .catalog
            .iter()
            .map(|p| &p["id"])
            .collect::<Vec<_>>(),
        [&json!(10), &json!(11), &json!(12)]
    );
    assert!(evidence.parts.iter().all(|p| p["role"] == "student"));
    assert!(evidence.parts.iter().any(|p| p["text"] == "帮我看看"));
    let note = format!("自动补讲第 1 单当时没讲到的题：新建第 {id} 单");
    assert_eq!(
        rows(
            store.connection(),
            "SELECT question_id FROM events WHERE text=? ORDER BY question_id",
            [note]
        )
        .unwrap(),
        [json!({"question_id":1}), json!({"question_id":id})]
    );
    scan(&mut store, at + TimeDelta::minutes(1));
    assert_eq!(children(&store).len(), 1);

    let mut q = json!({"id":id,"parts":evidence.parts,"image_catalog":evidence.catalog,"context_plan":ctx,"reading":reading});
    let tasks = json!([
        {"type":"阅读理解","material":"C 篇","targets":"28-31","images":[1]},
        {"type":"阅读理解","material":"D 篇","targets":"32-35","images":[2]},
        {"type":"完形填空","material":"合成完形","targets":"41-45","images":[3]}
    ]);
    let classify = |q: &Value, tasks: &Value| {
        let mut calls = vec![];
        let plan = Planner::classify_catalog(q, &PlanningOrder::default(), &Value::Null, &Value::Null,
            None, |_,_,purpose| {
                calls.push(purpose.is_some());
                Ok(if purpose.is_none() {
                    json!({"type":"阅读理解","scope":"specific","needs_answer":false,"tasks":[tasks[0]]})
                } else {
                    json!({"tasks":tasks,"source_question_ids":[1]})
                }.to_string())
            }).unwrap();
        assert_eq!(calls, [false, true]);
        assert_eq!(plan["context_plan"]["scope"], "remaining_batch");
        assert_eq!(
            plan["context_plan"]["delivered_tasks"],
            q["context_plan"]["delivered_tasks"]
        );
        plan
    };
    let plan = classify(&q, &tasks);
    let numbers = |t: &Value| {
        answer_autopilot::intake_text::question_numbers(t["targets"].as_str().unwrap())
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        plan["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(numbers)
            .collect::<Vec<_>>(),
        [vec![29], vec![32, 33, 34, 35], vec![42, 43, 45]]
    );
    assert_eq!(plan["needs_answer"], true);
    // Even with current student photos (AA-098 eligible), re-planning stays in remaining_batch.
    q["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"question_id":id,"id":999,"kind":"image","role":"student"}));
    let mut collision = tasks.clone();
    collision[1]["targets"] = "28,32-35".into();
    collision[1]["images"] = json!([1, 2]);
    assert_eq!(
        numbers(&classify(&q, &collision)["tasks"][1]),
        vec![28, 32, 33, 34, 35]
    );
    // One stable source page can identify a reworded title. A shared page cannot
    // identify two articles that use the same question numbers.
    let mut renamed = tasks.clone();
    q["context_plan"]["delivered_tasks"][0]["material"] = "A synthetic garden".into();
    renamed[0]["material"] = "Volunteers plant herbs".into();
    assert_eq!(numbers(&classify(&q, &renamed)["tasks"][0]), vec![29]);
    renamed[0]["material"] = "A synthetic garden".into();
    renamed[1]["material"] = "A synthetic bridge".into();
    renamed[1]["targets"] = "28-31".into();
    renamed[1]["images"] = json!([1, 2]);
    assert_eq!(
        numbers(&classify(&q, &renamed)["tasks"][1]),
        vec![28, 29, 30, 31]
    );
    // C and D can have identical question numbers on the very same source page.
    let shared_page = json!({"id":10,"question_id":1,"kind":"image","role":"student",
        "image_number":1,"text":"C\nA garden.\n1. Why?\n2. How?\nD\nA bridge.\n1. Where?\n2. When?"});
    let mut shared = q.clone();
    shared["image_catalog"] = json!([shared_page]);
    shared["parts"] = json!([shared_page,{"id":13,"question_id":1,"kind":"text","role":"student","text":"帮我看看"}]);
    shared["context_plan"]["delivered_tasks"] = json!([
        {"type":"阅读理解","material":"C 篇","targets":"1","page_ids":[10]}
    ]);
    let same_page_tasks = json!([
        {"type":"阅读理解","material":"C 篇","targets":"1,2","images":[1]},
        {"type":"阅读理解","material":"D 篇","targets":"1,2","images":[1]}
    ]);
    let same_page = classify(&shared, &same_page_tasks);
    let remaining = same_page["tasks"].as_array().unwrap();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0]["material"], "C 篇");
    assert_eq!(numbers(&remaining[0]), vec![2]);
    assert_eq!(remaining[1]["material"], "D 篇");
    assert_eq!(numbers(&remaining[1]), vec![1, 2]);

    q["context_plan"]["delivered_tasks"] = tasks.clone();
    let empty = classify(&q, &tasks);
    assert_eq!(empty["tasks"], json!([]));
    let db = store.connection();
    // A cleaned-image re-plan may empty the remaining tasks in ANSWERING.
    db.execute("UPDATE questions SET status='ANSWERING' WHERE id=?", [id])
        .unwrap();
    let mut stale = child.clone();
    stale["updated_at"] = 1.into();
    assert!(makeup::skip_if_complete(db, &stale, "ANSWERING", &empty).unwrap());
    assert_eq!(
        rows(db, "SELECT status FROM questions WHERE id=?", [id]).unwrap()[0]["status"],
        "ANSWERING"
    );
    assert!(makeup::skip_if_complete(db, child, "ANSWERING", &empty).unwrap());
    assert_eq!(
        rows(db, "SELECT status FROM questions WHERE id=?", [id]).unwrap()[0]["status"],
        "SKIPPED"
    );
    db.execute("UPDATE questions SET status='CLASSIFYING' WHERE id=?", [id])
        .unwrap();
    assert!(makeup::skip_if_complete(db, child, "CLASSIFYING", &empty).unwrap());
    assert_eq!(
        rows(db, "SELECT status,answer FROM questions WHERE id=?", [id]).unwrap()[0],
        json!({"status":"SKIPPED","answer":null})
    );
    assert_eq!(
        rows(
            db,
            "SELECT text FROM events WHERE question_id=? AND text LIKE '%已讲完全部题%'",
            [id]
        )
        .unwrap()
        .len(),
        2
    );
    scan(&mut store, at + TimeDelta::minutes(2));
    assert_eq!(children(&store).len(), 1);
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_ticket_067_auto_remaining_batch_test_mode() {
    use answer_autopilot::{config::Settings, worker::makeup};
    use chrono::{DateTime, TimeDelta, Utc};

    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("fixture.db")).unwrap();
    let mut st = Settings::load(dir.path());
    st.values["test_mode"] = true.into();
    st.values["test_group"] = "合成测试群".into();
    st.values["groups"] = json!(["合成正式群", "合成测试群"]);
    let at: DateTime<Utc> = "2026-01-08T09:00:00Z".parse().unwrap();
    let sent = (at - TimeDelta::minutes(5)).to_rfc3339();
    let db = store.connection();
    for (id, group) in [(1, "合成正式群"), (2, "合成测试群")] {
        // Both groups are enabled in SQLite, so only the test-mode group rule
        // can distinguish these otherwise identical eligible tickets.
        db.execute("INSERT INTO groups(name,enabled) VALUES(?,1)", [group])
            .unwrap();
        let context = json!({"scope":"specific","catalog_ids":[10*id]});
        let plan = json!([{"type":"阅读理解","material":"C 篇","targets":"1","images":[1]}]);
        let intent = json!({"reading":{"find_wrong":true,"explain":[],"writing":false}});
        db.execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,sent_at,kind,plan,context_plan,intent_result)
             VALUES(?,?,'合成学生','SENT',?,?,'阅读理解',?,?,?)",
            params![id, group, sent, sent, plan.to_string(), context.to_string(), intent.to_string()],
        )
        .unwrap();
        for (offset, kind, text) in [(0, "image", "合成卷页"), (1, "text", "帮我看看")] {
            db.execute(
                "INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,text,seen_at)
                 VALUES(?,?,?,'合成学生','left','student',?,?,?)",
                params![10 * id + offset, id, group, kind, text, sent],
            )
            .unwrap();
        }
    }
    let tx = store.connection_mut().transaction().unwrap();
    makeup::scan(&tx, &st, at).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        rows(
            store.connection(),
            "SELECT group_name,status,json_extract(context_plan,'$.photo_makeup_of') AS source
             FROM questions WHERE json_extract(context_plan,'$.remaining_makeup')=1",
            [],
        )
        .unwrap(),
        [json!({"group_name":"合成测试群","status":"READY","source":2})]
    );
}

/// Ticket 875: the student went through the seven cloze questions they had wrong, and a
/// misread mark on the page added two they had right.
#[test]
fn fs_ticket_119_a_listed_question_is_not_joined_by_every_mark_on_the_page() {
    use answer_autopilot::service::question_review::bind_marked_tasks;
    let added = |words: &str, explain: Value, targets: &str| {
        let photo = json!({"kind":"image","role":"student","question_id":7,"id":10,"image_number":1,"text":"synthetic page"});
        let q = json!({"id":7,"reading":{"find_wrong":true,"explain":explain},"image_catalog":[photo],
            "parts":[photo,{"id":12,"kind":"text","role":"student","text":words}],
            "grading":{"images":[{"status":"GRADED","image":1,"message_id":10,"materials":[{"type":"完形填空","material":"A quiet attic",
                "items":[{"number":"41","mark":"错"},{"number":"43","mark":"错"},{"number":"48","mark":"错"},{"number":"49","mark":"对"}]}]}]}});
        let tasks = [
            json!({"type":"完形填空","material":"A quiet attic（完形填空）","targets":targets,"images":[1],"focus":"合成追问"}),
        ];
        let out = bind_marked_tasks(&q, &tasks, &Default::default(), None);
        assert_eq!(out.len(), 1);
        out[0]["targets"].as_str().unwrap().to_owned()
    };
    let listed = "完形错了三个，第41个我选的C，43不知道意思，49为什么是褒义";
    assert_eq!(added(listed, json!([41, 43, 49]), "41,43,49"), "41,43,49");
    // The plan missed one the student named, and the page has it wrong.
    assert_eq!(added(listed, json!([41, 43, 49]), "41,49"), "41,43,49");
    // No list, a general request beside it, or a plan that goes well beyond the list: the
    // marked questions still join, so that none is left out.
    assert_eq!(added("老师帮我看看哪里错了", json!([]), "41"), "41,43,48");
    for words in [
        "错的题讲一下，尤其是41",
        "看看哪里错了，41不太懂",
        "做错了的讲一下，还有41",
        "错在哪，41",
        "打叉那几道，比如41",
    ] {
        assert_eq!(added(words, json!([41]), "41"), "41,43,48", "{words}");
    }
    assert_eq!(
        added("讲一下这些，还有41为什么", json!([41]), "41,42,44"),
        "41,42,43,44,48"
    );
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_ticket_066_review_whole_batch_without_confirmed_wrong_numbers() {
    use answer_autopilot::{model_prompts::PlanningOrder, planning::classifier::Planner};

    let pages = [
        json!({"kind":"image","role":"student","question_id":7,"id":10,"image_number":1,"text":"C. A garden. 28. Why? 29. How?"}),
        json!({"kind":"image","role":"student","question_id":7,"id":11,"image_number":2,"text":"D. A bridge. 32. Where? 33. When?"}),
    ];
    let base = json!({"id":7,"reading":{"find_wrong":true,"explain":[],"writing":false},
        "image_catalog":pages,"parts":[pages[0],pages[1],{"id":12,"kind":"text","role":"student","text":"请帮我看看卷子"}],
        "grading":{"images":[{"status":"GRADED","image":1,"materials":[{"items":[{"number":28,"mark":"对"}]}]}]}});
    let review_tasks = json!([
        {"type":"阅读理解","material":"C","targets":"28,29","images":[1]},
        {"type":"阅读理解","material":"D","targets":"32,33","images":[2]}
    ]);
    let check = |q: &Value, kind: &str, expect_review: bool| {
        let initial = json!({"scope":"specific","type":kind,"source_question_ids":[7],
            "tasks":[{"type":kind,"material":"C","targets":"28,29","images":[1]}]});
        let mut calls = Vec::new();
        let plan = Planner::classify_catalog(
            q,
            &PlanningOrder::default(),
            &Value::Null,
            &Value::Null,
            None,
            |messages, _, purpose| {
                calls.push(purpose.map(str::to_owned));
                match purpose {
                    None => Ok(initial.to_string()),
                    Some("batch_plan_review") => {
                        let first_response = messages[2]["content"].as_str().unwrap();
                        assert_eq!(serde_json::from_str::<Value>(first_response).unwrap(), initial);
                        assert!(messages[3]["content"].as_str().unwrap().contains("逐题核对"));
                        Ok(json!({"tasks":review_tasks,"source_question_ids":[7],"coverage":[{"image":1},{"image":2}]}).to_string())
                    }
                    _ => panic!("unexpected purpose {purpose:?}"),
                }
            },
        )
        .unwrap();
        if expect_review {
            assert_eq!(calls, [None, Some("batch_plan_review".to_owned())]);
            assert_eq!(plan["context_plan"]["scope"], "all_batch");
            assert_eq!(plan["tasks"][0]["images"], json!([1]));
            assert_eq!(plan["tasks"][1]["images"], json!([2]));
            assert_eq!(plan["tasks"][1]["targets"], "32,33");
            assert!(plan["reason"].as_str().unwrap().contains("没判出错题"));
        } else {
            assert_eq!(calls, [None]);
            assert_eq!(plan["context_plan"]["scope"], "specific");
        }
        plan
    };
    check(&base, "阅读理解", true);
    for (words, kind, expected) in [
        ("帮我看看呗", "阅读理解", true),
        ("刚考完试帮我看看", "七选五", true),
        ("看看哪里错了", "完形填空", true),
        ("看看哪里错了", "语法填空", true),
        ("老师看一眼错的两个题", "阅读理解", false),
        ("老师能看一下这两道错题吗", "阅读理解", false),
        ("老师红笔圈出来的题怎么快速定位?", "阅读理解", false),
        ("这题怎么定位", "阅读理解", false),
        (
            "我选错的原因都是没读懂对应句子，应该怎么避免",
            "客观题方法",
            false,
        ),
    ] {
        let mut q = base.clone();
        q["parts"][2]["text"] = words.into();
        check(&q, kind, expected);
    }
    let mut history_only = base.clone();
    history_only["parts"] = json!([{"kind":"text","role":"student","text":"这个B篇全错"}]);
    for page in history_only["image_catalog"].as_array_mut().unwrap() {
        page["question_id"] = 6.into();
    }
    check(&history_only, "阅读理解", false);
    for role in ["context", "record"] {
        let mut q = history_only.clone();
        let mut old_page = pages[0].clone();
        old_page["role"] = role.into();
        q["parts"].as_array_mut().unwrap().push(old_page);
        check(&q, "阅读理解", false);
    }
    let mut quoted = base.clone();
    quoted["parts"][2]["text"] = "帮我看看呗\n引用原文：请讲圈出的两道题".into();
    quoted["parts"][2]["student_text"] = "帮我看看呗".into();
    quoted["parts"][2]["quoted"] = json!({"text":"请讲圈出的两道题"});
    for role in ["context", "record"] {
        quoted["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"text","role":role,"text":"看一下这两道错题"}));
    }
    check(&quoted, "阅读理解", true);
    quoted["parts"][2]["student_text"] = "请讲圈出的题".into();
    check(&quoted, "阅读理解", false);
    let mut marked = base.clone();
    marked["grading"]["images"][0]["materials"][0]["items"][0]["mark"] = "错".into();
    check(&marked, "阅读理解", false);
    // An explicit verification overrides raw marks, including when it clears all of them.
    marked["grading"]["images"][0]["materials"][0]["verified_wrong"] = json!([]);
    check(&marked, "阅读理解", true);
    let mut verified = base.clone();
    verified["grading"]["images"][0]["materials"][0]["verified_wrong"] = json!([29]);
    verified["grading"]["status"] = "PARTIAL".into();
    check(&verified, "阅读理解", false);
    for grading in [
        Value::Null,
        json!({"status":"FAILED"}),
        json!({"status":"PARTIAL","images":[{"status":"GRADED","mark_warnings":["未归入篇目的批改：29"]}]}),
    ] {
        let mut q = base.clone();
        q["grading"] = grading;
        check(&q, "阅读理解", true);
    }
    let mut skipped = base.clone();
    skipped["reading"]["skip"] = json!([29]);
    let plan = check(&skipped, "阅读理解", true);
    assert_eq!(plan["tasks"][0]["targets"], "28");
    for (key, value) in [
        ("find_wrong", json!(false)),
        ("explain", json!([28])),
        ("writing", json!(true)),
    ] {
        let mut q = base.clone();
        q["reading"][key] = value;
        check(&q, "阅读理解", false);
    }
    check(&base, "读后续写", false);
    for (key, value) in [
        ("resend", json!({"numbers":[28]})),
        ("intent", json!({"material_source_question_id":7})),
    ] {
        let mut q = base.clone();
        q[key] = value;
        check(&q, "阅读理解", false);
    }
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_ticket_063_replay_passage_cases() {
    use answer_autopilot::planning::classifier::passage_pages::attach;

    let Some(path) = std::env::var_os("AA_PAGES_CASES") else {
        return;
    };
    let cases: Vec<Value> = serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
    let mut counts = [0; 3];
    let mut failed = Vec::new();
    for case in cases {
        let expected = &case["expect"];
        let mut tasks = case["tasks"].as_array().unwrap().clone();
        let mut want = tasks.clone();
        let category = if expected["same"] == true {
            0
        } else if let Some(additions) = expected["attach"].as_object() {
            for (task, pages) in additions {
                let images = want[task.parse::<usize>().unwrap()]["images"]
                    .as_array_mut()
                    .unwrap();
                images.extend(pages.as_array().unwrap().iter().cloned());
                images.sort_by_key(|n| n.as_i64().unwrap());
            }
            1
        } else {
            assert_eq!(expected["either"], true);
            2
        };
        attach(&case["q"], &mut tasks, &mut case["ctx"].clone());
        if category == 2 || tasks == want {
            counts[category] += 1;
        } else {
            for (i, (actual, expected)) in tasks.iter().zip(&want).enumerate() {
                if actual != expected {
                    failed.push(format!(
                        "#{} task {i}: wanted {}, got {}",
                        case["ticket"], expected["images"], actual["images"]
                    ));
                }
            }
        }
    }
    eprintln!("passed same/attach/either: {counts:?}");
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[cfg(feature = "native-ocr")]
#[test]
fn fs_ticket_063_unassigned_passage_joins_only_a_clear_match() {
    use answer_autopilot::planning::classifier::passage_pages::attach;

    let tasks = vec![
        json!({"type":"七选五","material":"潮汐","targets":"39","images":[1]}),
        json!({"type":"阅读理解","material":"C篇：蜂巢","targets":"29","images":[4,5]}),
        json!({"type":"阅读理解","material":"D篇：哲学","focus":"留意 Socrates 的论证","targets":"33","images":[2]}),
    ];
    let mut pages: Vec<_> = [
        "Consider wisdom, confidence and reflection.",
        "33. Which puzzle did Socrates design?",
        "D We study wisdom and confidence. Ask Socrates about reflection. Socrates draws a map. Follow Socrates across it. Socrates pauses. Then Socrates explains.",
        "How did the hive survive?",
        "C Beekeepers monitored honeycombs.",
    ].iter().enumerate().map(|(i, text)| json!({
        "id":11+i,"question_id":7,"role":"student","kind":"image","image_number":1+i,
        "text":text,"seen_at":if i==1 || i==2 {"2026-01-06T12:00:00+09:00"} else {"2026-01-06T12:05:00+09:00"}
    })).collect();
    let mut expected = tasks.clone();
    expected[2]["images"] = json!([2, 3]);
    let check = |pages: &[Value], tasks: &[Value], attaches: bool| {
        let q = json!({"id":7,"image_catalog":pages});
        let mut ctx = json!({"scope":"specific","source_question_ids":[7]});
        let mut planned = tasks.to_vec();
        let mut want = tasks.to_vec();
        if attaches {
            want[2]["images"]
                .as_array_mut()
                .unwrap()
                .push(pages[2]["image_number"].clone());
        }
        let notes = attach(&q, &mut planned, &mut ctx);
        assert_eq!(planned, want);
        assert_eq!(notes.len(), 1);
        let number = &pages[2]["image_number"];
        let action = if attaches {
            "按共同词并入《D篇：哲学》"
        } else {
            "未用上"
        };
        assert!(notes[0].starts_with(&format!("图片{number}{action}")));
    };
    check(&pages, &tasks, true);
    // Left alone once the planner has looked at the page and set it aside (AA-208).
    let mut ctx = json!({"scope":"specific","source_question_ids":[7],"coverage":[{"image":3,"note":"未讲：参考答案","skipped":true}]});
    let mut planned = tasks.clone();
    let q = json!({"id":7,"image_catalog":pages});
    assert!(attach(&q, &mut planned, &mut ctx).is_empty() && planned == tasks);

    let mut headings = pages.clone();
    headings[1]["text"] = "The Atlas. The Atlas. Copper and tin. Copper and tin.".into();
    headings[2]["text"] =
        "maps of\nThe shoreline and\nThe coast with\nCopper foil and\nCopper wire".into();
    check(&headings, &tasks, false);
    headings[1]["text"] = "Measure friction first. Why does friction change?".into();
    headings[2]["text"] = "Track friction here. Our poster reads Friction in Action.".into();
    check(&headings, &tasks, false); // one title-case occurrence of an ordinary word

    for word in ["However", "Before"] {
        let mut common = pages.clone();
        common[1]["text"] = format!("Read {word} slowly. Say {word} aloud.").into();
        common[2]["text"] = format!("Write {word} here. Add {word} there.").into();
        check(&common, &tasks, false);
    }

    // The bottom of the assigned photo happens to include a line from the next passage.
    let mut spillover = pages.clone();
    spillover[1]["text"] =
        "Which claim completes the argument?\nAt Meridia the cliffs rise.".into();
    spillover[2]["text"] = "We reached Meridia by boat. Maps of Meridia show a deep inlet.".into();
    check(&spillover, &tasks, false);
    spillover[1]["text"] = "Compare Meridia with the inlet. Why visit Meridia?".into();
    check(&spillover, &tasks, true);
    let mut extra = pages[4].clone();
    extra["id"] = 16.into();
    extra["image_number"] = 6.into();
    extra["text"] = "We sailed from meridia.".into();
    spillover.push(extra);
    let mut planned = tasks.clone();
    let notes = attach(
        &json!({"id":7,"image_catalog":spillover}),
        &mut planned,
        &mut json!({"scope":"specific"}),
    );
    assert_eq!(planned, tasks);
    assert_eq!(notes.len(), 2);
    for n in [3, 6] {
        assert!(
            notes
                .iter()
                .any(|note| note.starts_with(&format!("图片{n}未用上")))
        );
    }

    let mut abbreviations = pages.clone();
    abbreviations[1]["text"] = "Which gauge was calibrated?".into();
    abbreviations[2]["text"] = "Several LQMs were packed. Both LQMs were tested.".into();
    let mut named = tasks.clone();
    named[2]["focus"] = "比较 LQM 的测量结果".into();
    check(&abbreviations, &named, true);
    abbreviations[0]["text"] = "The lqms were calibrated.".into();
    check(&abbreviations, &named, false);

    let mut general = pages.clone();
    general[1]["text"] = "Compare cellulose and molecular structure. Networks can grow.".into();
    general[2]["text"] = "D Networks form molecular layers. Networks use cellulose. Inspect the molecular layers and cellulose.".into();
    check(&general, &tasks, false);
    general[2]["text"] = "A guide met Socrates once.".into();
    general[1]["text"] = pages[1]["text"].clone();
    check(&general, &tasks, false);

    for kind in ["七选五", "应用文"] {
        let mut shared = tasks.clone();
        shared[0]["type"] = kind.into();
        shared[0]["focus"] = "比较 socrates 的说法".into();
        check(&pages, &shared, false);
    }
    let mut two_names = pages.clone();
    two_names[3]["text"] = "A design by Corvin. What did Corvin build?".into();
    two_names[2]["text"] = "Ask Socrates and Corvin. Both Corvin and Socrates replied.".into();
    check(&two_names, &tasks, false);

    // Put another task's assigned page between the passage and its question page.
    let mut distant = pages.clone();
    distant.swap(0, 1);
    distant[0]["image_number"] = 1.into();
    distant[1]["image_number"] = 2.into();
    let mut spaced = tasks.clone();
    spaced[0]["images"] = json!([2]);
    spaced[2]["images"] = json!([1]);
    distant[2]["seen_at"] = "2026-01-06T12:10:00+09:00".into();
    check(&distant, &spaced, false);
    distant[2]["seen_at"] = "2026-01-06T12:01:00+09:00".into();
    check(&distant, &spaced, true);
    pages[2]["seen_at"] = "2026-01-06T12:10:00+09:00".into();
    check(&pages, &tasks, true); // catalog neighbors suffice without temporal proximity

    let mut phrase = tasks.clone();
    phrase[0]["focus"] = "关于 Bay 的故事".into();
    phrase[2]["focus"] = "留意 New Bay 的变化".into();
    let mut coast = pages.clone();
    coast[2]["text"] = "New Bay exports salt. New Bay trades wool.".into();
    check(&coast, &phrase, true);

    let mut writing = tasks.clone();
    writing[2]["type"] = "读后续写".into();
    check(&pages, &writing, false);
    let q = json!({"id":7,"image_catalog":pages});
    let mut ctx = json!({"scope":"specific"});
    for scope in ["all_batch", "remaining_batch"] {
        let mut planned = tasks.clone();
        let mut ctx = json!({"scope":scope});
        assert!(attach(&q, &mut planned, &mut ctx).is_empty());
        assert_eq!(planned, tasks);
    }
    for note in ["重复照片", "重发"] {
        let mut ctx = json!({"scope":"new","coverage":[{"image":3,"note":note}]});
        assert!(attach(&q, &mut tasks.clone(), &mut ctx).is_empty());
    }
    let mut resent = q.clone();
    resent["resend"] = json!({"numbers":[33]});
    assert!(attach(&resent, &mut tasks.clone(), &mut ctx).is_empty());
    for (field, value) in [
        ("role", json!("context")),
        ("question_id", json!(6)),
        ("crop_source_id", json!(12)),
    ] {
        let mut other = q.clone();
        other["image_catalog"][2][field] = value;
        assert!(attach(&other, &mut tasks.clone(), &mut ctx).is_empty());
    }
    let mut earlier_page = q.clone();
    earlier_page["image_catalog"][1]["text"] = "We met Socrates. Socrates kept a chart.".into();
    let mut planned = tasks.clone();
    planned[2]["images"] = json!([3]);
    assert_eq!(attach(&earlier_page, &mut planned, &mut ctx).len(), 1);
    assert_eq!(planned, expected);
}

#[test]
fn fs_ticket_073_parallel_grammar_followups_keep_both_quoted_prompts() {
    use answer_autopilot::planning::quoted::resolve;
    let words = "which 引导的从句都需要主语吗";
    let ask = |id: i64, quote: &str| {
        json!({
            "role":"student", "kind":"text", "id":id, "student_text":words, "text":words,
            "quoted":{"text":quote, "source":"unresolved"}
        })
    };
    let q = json!({"parts":[
        ask(11, "I see a bird which sings every morning."),
        ask(12, "This is the book which I found yesterday."),
    ]});
    let mut tasks = vec![
        json!({"type":"其他英语问题","material":words,"focus":"","targets":"全部"}),
        json!({"type":"作文其他","material":"另一个独立问题","focus":"写作","targets":"全部"}),
    ];
    for _ in 0..2 {
        tasks = resolve(&q, tasks).unwrap();
        let ids = tasks
            .iter()
            .filter_map(|task| task["quoted_rule"].as_i64())
            .collect::<Vec<_>>();
        assert_eq!(ids, [11, 12]);
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0]["type"], "作文其他");
    }
}

#[test]
fn fs_ticket_072_same_words_on_distinct_quotes_stay_in_one_ticket() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(&home.path().join("test.db")).unwrap();
    let db = store.connection_mut();
    let at = "2026-01-06T12:00:00+09:00";
    let first = r#"{"sender":"合成老师","text":"请结合前面一句的上下文判断这个空的结构，第11空"}"#;
    let second = r#"{"sender":"合成老师","text":"请结合前面一句的上下文判断这个空的结构，第12空"}"#;
    let other =
        r#"{"sender":"另一合成老师","text":"请结合前面一句的上下文判断这个空的结构，第12空"}"#;
    let reordered =
        r#"{"text":"请结合前面一句的上下文判断这个空的结构，第12空", "sender":"合成老师"}"#;
    let mut ticket = None;
    for (target, retained) in [
        (Some(first), true),
        (Some(second), true),
        (Some(other), true),
        (None, true),
        (Some(first), false),
        (Some(reordered), false),
        (None, false),
    ] {
        // The first twenty quoted characters can be the same on different questions.
        let mut reply = msg("合成组", "学生甲", "text", "老师这里怎么判断呢");
        reply.quoted_json = target;
        let (qid, mid) = record_student(db, &reply, false, 100., at).unwrap();
        assert_eq!(*ticket.get_or_insert(qid), qid);
        let part = rows(
            db,
            "SELECT role,question_id,quote FROM messages WHERE id=?",
            [mid],
        )
        .unwrap()
        .pop()
        .unwrap();
        assert_eq!(
            part["role"],
            if retained { "student" } else { "recalled" },
            "{mid}"
        );
        assert_eq!(part["question_id"], json!(retained.then_some(qid)));
        assert_eq!(part["quote"], json!(target));
    }
    let id = ticket.unwrap();
    let row = &rows(db, "SELECT * FROM questions WHERE id=?", [id]).unwrap()[0];
    let evidence =
        answer_autopilot::question_context::before_photo_reviews(&store, row, "合成助教", 20)
            .unwrap();
    assert_eq!(evidence.parts.len(), 4);
    assert!(
        evidence.parts[0]["quoted"]["text"]
            .as_str()
            .unwrap()
            .ends_with("第11空")
    );
    assert!(
        evidence.parts[1]["quoted"]["text"]
            .as_str()
            .unwrap()
            .ends_with("第12空")
    );
    assert_eq!(evidence.parts[2]["quoted"]["sender"], "另一合成老师");
    assert!(evidence.parts[3]["quoted"].is_null());
}

#[test]
fn fs_ticket_064_same_read_duplicate_messages_are_recalled() {
    use answer_autopilot::{
        config::Settings,
        cursor::{
            delivery::Result, read_anchor::Changes, reader_data, reader_roles::TeacherMemory,
        },
    };
    struct Material;
    impl reader_data::Material for Material {
        fn photo(
            &mut self,
            _: &rusqlite::Connection,
            _: usize,
        ) -> Result<(String, Option<String>)> {
            Ok((
                "synthetic OCR".into(),
                Some("synthetic-original.png".into()),
            ))
        }
        fn save_thumb(&mut self, _: usize, _: i64) {}
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            None
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(home.path());
    settings.values["local_intent_enabled"] = false.into();
    let mut store = Store::open(home.path().join("test.db").as_path()).unwrap();
    let db = store.connection_mut();
    let group = "合成组";
    let text = |words: &str| json!({"side":"left","kind":"text","sender":"甲同学","text":words,"fingerprint":words});
    let image = |fp: &str| json!({"side":"left","kind":"image","sender":"甲同学","fingerprint":fp});
    let mut memory = TeacherMemory::default();
    let mut changes = Changes::default();
    let at = "2026-01-06T12:00:00+09:00";
    let view = [
        text("33,34"),
        text(" 33,34 "),
        text("33,34"),
        image("one"),
        image("two"),
    ];
    reader_data::ingest(
        db,
        &mut memory,
        &settings,
        group,
        &view,
        false,
        at,
        100.,
        &mut Material,
        &mut changes,
    )
    .unwrap();
    let messages = rows(
        db,
        "SELECT id,kind,role,question_id FROM messages ORDER BY id",
        [],
    )
    .unwrap();
    let id = messages[0]["question_id"].as_i64().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|p| p["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["student", "recalled", "recalled", "student", "recalled"]
    );
    for p in messages.iter().filter(|p| p["role"] == "recalled") {
        assert!(p["question_id"].is_null());
    }
    assert_eq!(messages[3]["question_id"], id);
    let events = rows(
        db,
        "SELECT text,level FROM events WHERE text LIKE '同一次读入的重复消息已合并：%'",
        [],
    )
    .unwrap();
    assert_eq!(
        events,
        vec![json!({"text":"同一次读入的重复消息已合并：3 条","level":"INFO"})]
    );
    // Genuine repetition in a later read remains part of the same question.
    reader_data::ingest(
        db,
        &mut memory,
        &settings,
        group,
        &[text("33,34"), image("three")],
        false,
        "2026-01-06T12:01:00+09:00",
        160.,
        &mut Material,
        &mut changes,
    )
    .unwrap();
    assert_eq!(
        rows(db, "SELECT id FROM messages WHERE question_id=?", [id])
            .unwrap()
            .len(),
        4
    );
    assert_eq!(rows(db, "SELECT id FROM questions", []).unwrap().len(), 1);

    // A duplicate cannot invalidate an already claimed revision or queue an intent review.
    db.execute(
        "UPDATE questions SET status='CLASSIFYING',updated_at=160 WHERE id=?",
        [id],
    )
    .unwrap();
    let (duplicate_ticket, duplicate_message) = record_student(
        db,
        &msg(group, "甲同学", "text", "33,34"),
        true,
        161.,
        "2026-01-06T12:01:00+09:00",
    )
    .unwrap();
    assert_eq!(duplicate_ticket, id);
    assert_eq!(
        rows(
            db,
            "SELECT status,updated_at FROM questions WHERE id=?",
            [id]
        )
        .unwrap(),
        vec![json!({"status":"CLASSIFYING","updated_at":160.0})]
    );
    assert_eq!(
        rows(
            db,
            "SELECT role,question_id FROM messages WHERE id=?",
            [duplicate_message]
        )
        .unwrap(),
        vec![json!({"role":"recalled","question_id":null})]
    );
    assert!(
        rows(
            db,
            "SELECT key FROM kv WHERE key=?",
            [format!("review:{id}")]
        )
        .unwrap()
        .is_empty()
    );
    for (g, sender) in [(group, "乙同学"), ("另一合成组", "甲同学")] {
        let (other, part) = record_student(
            db,
            &msg(g, sender, "text", "33,34"),
            false,
            161.,
            "2026-01-06T12:01:00+09:00",
        )
        .unwrap();
        assert_ne!(other, id);
        assert_eq!(
            rows(
                db,
                "SELECT role,question_id FROM messages WHERE id=?",
                [part]
            )
            .unwrap(),
            vec![json!({"role":"student","question_id":other})]
        );
    }
}

#[test]
fn fs_ticket_006_verified_reply_preserves_choice_disputes_and_questions() {
    struct RecordedIntent(usize);
    impl LocalModel for RecordedIntent {
        fn model(&self) -> &str {
            "fixture"
        }

        fn chat(
            &self,
            _: &Value,
            _: Option<Duration>,
            _: Option<Duration>,
        ) -> Result<Value, String> {
            Ok(json!({"done":true,"message":{"content":json!({"category":self.0}).to_string()}}))
        }
    }

    let payload = |words: &str, source: &str| {
        json!({
            "history": [{"id":1,"status":"SENT","targets":"12","answer":"第12空用 walk。"}],
            "parts": [{
                "kind":"text","text":words,"student_text":words,
                "quoted":{"source":source,"question_id":1,"text":"第12空用 walk。"}
            }]
        })
    };
    for (words, source, recorded, expected) in [
        ("老师这空选drive", "answer", 1, 6),
        ("老师为什么不选 drive？", "answer", 2, 6),
        ("老师这里可以用别的动词吗", "answer", 9, 2),
        ("好的谢谢老师", "answer", 7, 7),
        ("老师这空选drive", "student", 1, 1),
    ] {
        let p = payload(words, source);
        let fresh = classify(&p, &RecordedIntent(recorded), &Value::Null).unwrap();
        assert_eq!(fresh["category"], expected, "{words}");
        let old = json!({"category":recorded,"input_sha256":fresh["input_sha256"],"action":if recorded <= 6 {"PLAN"} else {"IGNORE"}});
        let reused = classify(&p, &RecordedIntent(recorded), &old).unwrap();
        assert_eq!(reused["category"], expected, "{words}");
        assert_eq!(
            reused["action"],
            if expected <= 6 { "PLAN" } else { "IGNORE" }
        );
        assert_eq!(reused["reused"], true);
    }
    let mut mixed = payload("老师这里可以用别的动词吗", "answer");
    mixed["parts"].as_array_mut().unwrap().push(json!({
        "kind":"text","text":"还有第13题帮我讲一下"
    }));
    let routed = classify(&mixed, &RecordedIntent(9), &Value::Null).unwrap();
    assert_eq!(routed["category"], 5);
    let reused = classify(&mixed, &RecordedIntent(9), &routed).unwrap();
    assert_eq!(reused["category"], 5);

    let q = json!({"student":"同学","history":[
        {"id":1,"status":"SENT","answer":"旧结论","summary":"12 B","parts":[
            {"id":3,"kind":"image","text":"印刷原题和上下文"}
        ]}
    ]});
    let t = json!({"quoted_reading":1,"images":[]});
    let evidence = turns::history(&q, &t, &[], false, false, 1, true);
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0]["role"], "user");
    assert!(
        evidence[0]["content"]
            .as_str()
            .unwrap()
            .contains("印刷原题和上下文")
    );
}

fn msg<'a>(group: &'a str, sender: &'a str, kind: &'a str, text: &'a str) -> StudentMessage<'a> {
    StudentMessage {
        group,
        sender,
        kind,
        text,
        image_path: (kind == "image").then_some("thumbs/synthetic_page.jpg"),
        fingerprint: text,
        quoted_json: None,
    }
}

fn answer_window() -> (
    tempfile::TempDir,
    Store,
    answer_autopilot::config::Settings,
    chrono::DateTime<chrono::Utc>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut st = answer_autopilot::config::Settings::load(dir.path());
    st.values.insert("duty_hours".into(), "19:00-08:00".into());
    st.values
        .insert("duty_timezone".into(), "Asia/Tokyo".into());
    let opens = "2026-12-08T19:00:00+09:00".parse().unwrap();
    (dir, store, st, opens)
}

#[test]
fn fs_ticket_055_waiting_ticket_starts_its_clock_on_worker_admission() {
    use answer_autopilot::worker::{self, Job};
    use chrono::TimeDelta;

    struct Offline;
    impl LocalModel for Offline {
        fn model(&self) -> &str {
            "fixture"
        }
        fn chat(
            &self,
            _: &Value,
            _: Option<Duration>,
            _: Option<Duration>,
        ) -> Result<Value, String> {
            Err("offline fixture".into())
        }
    }

    let (_dir, mut store, mut st, opens) = answer_window();
    let morning = opens - TimeDelta::hours(10);
    let before = opens - TimeDelta::seconds(1);
    let closed = opens + TimeDelta::hours(13);
    let at = morning.to_rfc3339();
    let seconds = morning.timestamp() as f64;
    let add = |store: &mut Store, words: &str, time| {
        record_student(
            store.connection_mut(),
            &msg("测试", "学生甲", "text", words),
            true,
            time,
            &at,
        )
        .unwrap()
        .0
    };
    let row = |store: &Store, id| {
        rows(
            store.connection(),
            "SELECT * FROM questions WHERE id=?",
            [id],
        )
        .unwrap()
        .pop()
        .unwrap()
    };
    let id = add(&mut store, "请讲第一题", seconds);
    assert!(
        worker::scheduled(&store, &st, before, None)
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&store, id)["status"], "READY");

    // Local intake can still merge a supplement, without starting an answer or its deadline.
    assert_eq!(add(&mut store, "还有第二题", seconds + 200.), id);
    assert_eq!(
        worker::scheduled(&store, &st, before, None).unwrap(),
        [Job::Review(id)]
    );
    worker::review::supplement(&mut store, id, &Offline).unwrap();
    assert_eq!(row(&store, id)["status"], "COLLECTING");
    assert_eq!(add(&mut store, "请一起解释原因", seconds + 210.), id);
    assert!(
        worker::scheduled(&store, &st, before, None)
            .unwrap()
            .is_empty()
    );
    assert!(!worker::start_model(&mut store, &st, id, before).unwrap());
    assert_eq!(row(&store, id)["ack_state"], "PENDING");

    assert_eq!(
        worker::scheduled(&store, &st, opens, None).unwrap(),
        [Job::Model(id)]
    );
    // A job left in the channel until closing has still made no model call.
    assert!(!worker::start_model(&mut store, &st, id, closed).unwrap());
    let key = format!("deadline_from:{id}");
    assert!(store.get(&key).unwrap().is_none());
    let next_open = opens + TimeDelta::days(1);
    assert!(worker::start_model(&mut store, &st, id, next_open).unwrap());
    let start = next_open.timestamp() as f64;
    assert_eq!(store.get(&key).unwrap(), Some(json!(start)));

    st.values.insert("max_attempts".into(), 1.into());
    st.values
        .insert("answer_deadline_minutes".into(), 60.into());
    store
        .connection()
        .execute("UPDATE questions SET status='CLASSIFYING' WHERE id=?", [id])
        .unwrap();
    worker::retry(
        &store,
        &row(&store, id),
        "CLASSIFYING",
        "fixture",
        false,
        &st,
        start + 1.,
    )
    .unwrap();
    assert_eq!(row(&store, id)["status"], "READY");
    assert!(worker::start_model(&mut store, &st, id, next_open + TimeDelta::minutes(2)).unwrap());
    assert_eq!(store.get(&key).unwrap(), Some(json!(start)));
    worker::retry(
        &store,
        &row(&store, id),
        "READY",
        "fixture",
        false,
        &st,
        start + 3601.,
    )
    .unwrap();
    assert_eq!(row(&store, id)["status"], "FAILED");

    // A second waiting question has a deterministic single-stem plan. Its normal classification
    // makes the acknowledgement due at opening. Replay the receipt to check the delivery delay.
    let words = "这道题为什么不选B？";
    let receipt = add(&mut store, words, seconds);
    let stem = "12. What does the student mean?";
    let (ticket, photo) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", stem),
        true,
        seconds + 1.,
        &at,
    )
    .unwrap();
    assert_eq!(ticket, receipt);
    assert!(
        worker::scheduled(&store, &st, before, None)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        worker::scheduled(&store, &st, opens, None).unwrap(),
        [Job::Model(receipt)]
    );
    assert!(worker::start_model(&mut store, &st, receipt, opens).unwrap());
    let page =
        json!({"id":photo,"question_id":receipt,"kind":"image","image_number":1,"text":stem});
    let mut q =
        json!({"id":receipt,"parts":[{"kind":"text","text":words},page],"image_catalog":[page]});
    let mut row_for_receipt = row(&store, receipt);
    assert!(matches!(
        worker::begin(
            &mut store,
            &st,
            &mut row_for_receipt,
            &mut q,
            &Offline,
            opens.timestamp() as f64
        )
        .unwrap(),
        worker::IntakeOutcome::Classified
    ));
    let db = store.connection();
    let delay = st.values["answer_delay_seconds"].as_f64().unwrap();
    let ready = |time| {
        answer_autopilot::cursor::queue::schedule(db, &["测试".into()], time, delay, true)
            .unwrap()
            .ready
    };
    let ack_at = opens.timestamp() as f64;
    assert_eq!(ready(ack_at)["测试"]["kind"], "ack");
    db.execute(
        "UPDATE questions SET status='ANSWERED',ack_state='SENT',ack_at=? WHERE id=?",
        params![ack_at, receipt],
    )
    .unwrap();
    assert!(ready(ack_at + delay - 1.).is_empty());
    assert_eq!(ready(ack_at + delay)["测试"]["kind"], "answer");
}

#[test]
fn fs_ticket_057_deadline_origin_by_creation_window() {
    use answer_autopilot::worker::start_model;
    use chrono::TimeDelta;

    let (_dir, mut store, st, opens) = answer_window();
    let admitted = opens + TimeDelta::minutes(5);
    for (student, created, expected) in [
        ("甲", opens - TimeDelta::seconds(1), admitted),
        ("乙", opens, opens),
    ] {
        let db = store.connection();
        db.execute(
            "INSERT INTO questions(group_name,student,status,created_at) VALUES('fixture',?,'READY',?)",
            params![student, created.to_rfc3339()],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        for when in [admitted, admitted + TimeDelta::minutes(1)] {
            assert!(start_model(&mut store, &st, id, when).unwrap());
            assert_eq!(
                store.get(&format!("deadline_from:{id}")).unwrap(),
                Some(json!(expected.timestamp() as f64))
            );
        }
    }
}

#[test]
fn fs_delivery_056_reopened_older_ticket_cannot_deadlock_a_later_answer() {
    use answer_autopilot::{
        cursor::queue,
        worker::{self, Job::Model},
    };
    let (_dir, store, st, opens) = answer_window();
    let now = opens.timestamp() as f64;
    let groups = ["测试".to_owned()];
    let db = store.connection();
    for (id, student, status, ack) in [
        (1, "甲", "READY", "SENT"),
        (2, "乙", "READY", "DUE"),
        (3, "甲", "ANSWERED", "SENT"),
    ] {
        db.execute("INSERT INTO questions(id,group_name,student,status,ack_state,created_at,updated_at) VALUES(?,'测试',?,?,?,?,?)",params![id,student,status,ack,opens.to_rfc3339(),now]).unwrap();
    }
    for state in ["READY", "COLLECTING", "CLASSIFIED"] {
        db.execute("UPDATE questions SET status=? WHERE id=1", [state])
            .unwrap();
        for ack in ["PENDING", "SENT", "DUE"] {
            db.execute("UPDATE questions SET ack_state=? WHERE id=1", [ack])
                .unwrap();
            assert!(
                !worker::scheduled(&store, &st, opens, None)
                    .unwrap()
                    .contains(&Model(1))
            );
            db.execute("UPDATE questions SET ack_state='DUE' WHERE id=2", [])
                .unwrap();
            for summary in [true, false] {
                assert_eq!(
                    queue::jobs(db, &groups, now, 0., summary).unwrap()["测试"]["row"]["id"],
                    2
                );
            }
            db.execute("UPDATE questions SET ack_state='SENT' WHERE id=2", [])
                .unwrap();
            for summary in [true, false] {
                assert_eq!(
                    queue::jobs(db, &groups, now, 0., summary).unwrap()["测试"]["row"]["id"],
                    3,
                    "{state}/{ack}"
                );
            }
        }
    }
    db.execute("UPDATE questions SET status='READY' WHERE id=1", [])
        .unwrap();
    db.execute("UPDATE questions SET status='SENT' WHERE id=3", [])
        .unwrap();
    assert!(
        worker::scheduled(&store, &st, opens, None)
            .unwrap()
            .contains(&Model(1))
    );
    assert_eq!(
        queue::jobs(db, &groups, now, 0., true).unwrap()["测试"]["row"]["id"],
        1
    );
}

#[test]
fn fs_ticket_087_same_student_waits_for_final_delivery_receipt() {
    use answer_autopilot::worker::{self, Job::Model};

    let (_dir, mut store, st, opens) = answer_window();
    for (id, group, student, status) in [
        (1, "测试", "甲", "ANSWERED"),
        (2, "测试", "甲", "READY"),
        (3, "测试", "乙", "READY"),
        (4, "别群", "甲", "READY"),
    ] {
        store.connection().execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            params![id, group, student, status, opens.to_rfc3339(), opens.timestamp()],
        ).unwrap();
    }
    for (active, waiting) in [(1, 2), (2, 1)] {
        for status in ["ANSWERED", "SENDING"] {
            store.connection().execute(
                "UPDATE questions SET status=CASE WHEN id=? THEN ? ELSE 'READY' END WHERE id IN (1,2)",
                params![active, status],
            ).unwrap();
            let jobs = worker::scheduled(&store, &st, opens, None).unwrap();
            assert_eq!(jobs, [Model(3), Model(4)]);
            assert!(!worker::start_model(&mut store, &st, waiting, opens).unwrap());
        }
    }
    store
        .connection()
        .execute("UPDATE questions SET status='SENT' WHERE id=2", [])
        .unwrap();
    assert!(
        worker::scheduled(&store, &st, opens, None)
            .unwrap()
            .contains(&Model(1))
    );
    // A job enqueued before the delivery began must recheck on dequeue.
    store
        .connection()
        .execute("UPDATE questions SET status='SENDING' WHERE id=2", [])
        .unwrap();
    assert!(!worker::start_model(&mut store, &st, 1, opens).unwrap());
    store
        .connection()
        .execute("UPDATE questions SET status='SENT' WHERE id=2", [])
        .unwrap();
    assert!(worker::start_model(&mut store, &st, 1, opens).unwrap());
}

#[test]
fn fs_ticket_105_prequeued_model_waits_until_performance_check_ends() {
    use answer_autopilot::worker;
    let (_dir, mut store, st, opens) = answer_window();
    store
        .connection()
        .execute(
            "INSERT INTO questions(id,group_name,student,status,created_at) VALUES(1,'测试','合成甲','READY',?)",
            [opens.to_rfc3339()],
        )
        .unwrap();
    store.put("paused", &json!(true)).unwrap();
    assert!(!worker::start_model(&mut store, &st, 1, opens).unwrap());
    assert!(store.get("deadline_from:1").unwrap().is_none());
    store.put("paused", &json!(false)).unwrap();
    assert!(worker::start_model(&mut store, &st, 1, opens).unwrap());
    assert!(store.get("deadline_from:1").unwrap().is_some());
}

#[test]
fn fs_ticket_056_started_and_manually_reopened_tickets_finish_outside_window() {
    use answer_autopilot::worker::{self, Job::Model};
    use chrono::TimeDelta;

    let (_dir, mut store, st, opens) = answer_window();
    let closed = opens - TimeDelta::minutes(1);
    let created = opens - TimeDelta::hours(12);
    for (id, student, status) in [
        (1, "甲", "READY"),
        (2, "甲", "READY"),
        (3, "乙", "READY"),
        (4, "乙", "CLASSIFIED"),
        (5, "丙", "CLASSIFYING"),
        (6, "丁", "ANSWERING"),
        (7, "戊", "READY"),
        (8, "己", "READY"),
        (9, "庚", "READY"),
    ] {
        store.connection().execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,updated_at) VALUES(?,'测试',?,?,?,?)",
            params![id, student, status, created.to_rfc3339(), created.timestamp()],
        ).unwrap();
    }
    store
        .put("deadline_from:2", &json!(created.timestamp()))
        .unwrap();
    let db = store.connection();
    db.execute("UPDATE questions SET attempts=1 WHERE id=3", [])
        .unwrap();
    db.execute(
        "UPDATE questions SET ack_state='SENT',ack_at=? WHERE id=7",
        [created.timestamp()],
    )
    .unwrap();
    db.execute(
        "UPDATE questions SET next_try_at=? WHERE id=8",
        [closed.timestamp() + 3],
    )
    .unwrap();
    db.execute("UPDATE questions SET context_searched=1 WHERE id=9", [])
        .unwrap();
    worker::recover(&mut store, &st).unwrap();
    // An old in-flight answer can receive a supplement immediately after restart. Recollection
    // clears its plan and retry fields, but must preserve its original clock and off-hours eligibility.
    let added = closed - TimeDelta::minutes(3);
    assert_eq!(
        record_student(
            store.connection_mut(),
            &msg("测试", "丁", "text", "补充第二题的题干"),
            false,
            added.timestamp() as f64,
            &added.to_rfc3339(),
        )
        .unwrap()
        .0,
        6
    );
    let jobs = worker::scheduled(&store, &st, closed, None).unwrap();
    assert_eq!(
        jobs,
        [Model(2), Model(3), Model(5), Model(6), Model(7), Model(9)]
    );
    let jobs = worker::scheduled(&store, &st, closed + TimeDelta::seconds(3), None).unwrap();
    assert!(jobs.contains(&Model(8)));
    assert!(worker::start_model(&mut store, &st, 5, closed).unwrap());
    assert_eq!(
        store.get("deadline_from:5").unwrap().unwrap().as_f64(),
        Some(created.timestamp() as f64)
    );
    assert!(worker::start_model(&mut store, &st, 2, closed).unwrap());
    assert_eq!(
        store.get("deadline_from:2").unwrap(),
        Some(json!(created.timestamp()))
    );
    // Reopening the window must not dispatch the older waiting ticket alongside the manual job.
    store
        .connection()
        .execute("UPDATE questions SET status='CLASSIFYING' WHERE id=2", [])
        .unwrap();
    assert!(
        !worker::scheduled(&store, &st, opens, None)
            .unwrap()
            .contains(&Model(1))
    );
    assert!(!worker::start_model(&mut store, &st, 1, opens).unwrap());
    store
        .connection()
        .execute("UPDATE questions SET status='SENT' WHERE id IN (2,3)", [])
        .unwrap();
    assert!(
        worker::scheduled(&store, &st, opens, None)
            .unwrap()
            .contains(&Model(1))
    );
    assert!(
        worker::scheduled(&store, &st, closed, None)
            .unwrap()
            .contains(&Model(4))
    );
}

struct AckReading {
    category: u8,
}
impl LocalModel for AckReading {
    fn model(&self) -> &str {
        "offline"
    }
    fn chat(
        &self,
        body: &Value,
        _: Option<Duration>,
        _: Option<Duration>,
    ) -> Result<Value, String> {
        let content = if body["format"]["properties"]["category"].is_object() {
            json!({"category": self.category})
        } else {
            json!({"ack_only":true,"writing":false,"find_wrong":false,"knows_result":false,
                "asks_meaning":false,"material_study_only":false,"draft_requested":false})
        };
        Ok(json!({"done":true,"message":{"content":content.to_string()}}))
    }
}

#[test]
fn fs_ticket_065_stickers_after_thanks() {
    use answer_autopilot::{question_context, worker};

    let sticker = ("Q", None);
    let original = ("", Some("synthetic/page.png"));
    let sentence = ("Which sentence describes the picture?", None);
    for (words, photos, expected) in [
        ("谢谢老师", vec![sticker, sticker], "IGNORED"),
        ("", vec![("", None)], "IGNORED"),
        ("谢谢老师", vec![sentence], "CLASSIFYING"),
        ("谢谢老师", vec![original], "CLASSIFYING"),
        ("老师这题为什么选B", vec![sticker], "ANSWERED"),
        ("老师为什么要用过去时", vec![sticker], "CLASSIFYING"),
        ("谢谢老师", vec![sticker, original], "CLASSIFYING"),
        ("", vec![(" 字，2 Q！", None)], "IGNORED"),
        ("", vec![(" 字，2 Q！A", None)], "CLASSIFYING"),
    ] {
        for enabled in [true, false] {
            let (_dir, mut store, mut st, at) = answer_window();
            st.values
                .insert("local_intent_enabled".into(), enabled.into());
            let db = store.connection();
            db.execute(
                "INSERT INTO questions(group_name,student,status,created_at,updated_at)
                 VALUES('测试','学生甲','READY',?,1)",
                [at.to_rfc3339()],
            )
            .unwrap();
            let id = db.last_insert_rowid();
            let add = |kind: &str, text: &str, path: Option<&str>| {
                db.execute(
                    "INSERT INTO messages(group_name,sender,role,question_id,kind,text,image_path)
                     VALUES('测试','学生甲','student',?,?,?,?)",
                    params![id, kind, text, path],
                )
                .unwrap();
            };
            if !words.is_empty() {
                add("text", words, None);
            }
            for &(ocr, path) in &photos {
                add("image", ocr, path);
            }
            let mut row = rows(db, "SELECT * FROM questions WHERE id=?", [id])
                .unwrap()
                .remove(0);
            let evidence =
                question_context::before_photo_reviews(&store, &row, "老师", 1500).unwrap();
            let mut q = json!({"id":id,"parts":evidence.parts,"image_catalog":evidence.catalog});
            worker::begin(
                &mut store,
                &st,
                &mut row,
                &mut q,
                &AckReading { category: 1 },
                2.,
            )
            .unwrap();
            let db = store.connection();
            let status: String = db
                .query_row("SELECT status FROM questions WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(status, expected, "{words} {photos:?}");
            if words.is_empty() && expected == "IGNORED" {
                assert!(
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE text LIKE '%只发了表情%')",
                        [],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap()
                );
            }
            if enabled && words == "谢谢老师" {
                assert_eq!(q["reading"]["ack_only"], true);
            }
        }
    }
}

#[test]
fn fs_ticket_065_protected_sticker_reply_is_not_ignored() {
    use answer_autopilot::{question_context, worker};
    use chrono::TimeDelta;

    let (_dir, mut store, mut st, at) = answer_window();
    // Without a local reading, bare_ack remains true even for a protected request.
    st.values
        .insert("local_intent_enabled".into(), false.into());
    let db = store.connection();
    let prior = (at - TimeDelta::minutes(10)).to_rfc3339();
    let sent = (at - TimeDelta::minutes(5)).to_rfc3339();
    let received = at.to_rfc3339();
    db.execute(
        "INSERT INTO questions(group_name,student,status,created_at,sent_at,answer)
         VALUES('测试','学生甲','SENT',?,?,'请把题目页补发给我。')",
        params![prior, sent],
    )
    .unwrap();
    db.execute(
        "INSERT INTO questions(group_name,student,status,created_at,updated_at)
         VALUES('测试','学生甲','READY',?,?)",
        params![received, at.timestamp() as f64],
    )
    .unwrap();
    let id = db.last_insert_rowid();
    // The separate reminder triggers the existing protected_request path because
    // requested_material::supplied only accepts text materials.
    for (kind, text) in [("text", "谢谢老师"), ("image", "Q"), ("text", "@甲老师")] {
        db.execute(
            "INSERT INTO messages(group_name,sender,side,role,question_id,kind,text,seen_at)
             VALUES('测试','学生甲','left','student',?,?,?,?)",
            params![id, kind, text, received],
        )
        .unwrap();
    }
    let mut row = rows(db, "SELECT * FROM questions WHERE id=?", [id])
        .unwrap()
        .remove(0);
    let evidence = question_context::before_photo_reviews(&store, &row, "老师", 1500).unwrap();
    let mut q = json!({"id":id,"parts":evidence.parts,"history":evidence.history,
        "image_catalog":evidence.catalog,"context_plan":evidence.plan});
    assert_eq!(q["history"][0]["answer"], "请把题目页补发给我。");
    let outcome = worker::begin(
        &mut store,
        &st,
        &mut row,
        &mut q,
        &AckReading { category: 7 },
        at.timestamp() as f64 + 120.,
    )
    .unwrap();
    assert!(matches!(outcome, worker::IntakeOutcome::Plan));
    assert_eq!(q["parts"].as_array().unwrap().len(), 2);
    assert_eq!(q["parts"][0]["text"], "谢谢老师");
    let status: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "CLASSIFYING");
}

#[test]
fn fs_ticket_007_teacher_mentions_preserve_pending_work_and_isolate_unresolved_reminders() {
    use answer_autopilot::{
        config::Settings, cursor::reader_roles::TeacherMemory, intake_text::teacher_reminder,
        question_context, worker,
    };

    // Replay both local replies which originally discarded the reminder (no network).
    let thanks = AckReading { category: 7 };
    for text in [
        "@甲老师",
        "＠英语答疑助教乙老师",
        "@甲老师 ＠乙老师",
        "@甲老师@乙老师",
        "@甲老师\x1e＠乙助教",
    ] {
        assert!(teacher_reminder(text), "{text}");
    }
    for text in [
        "谢谢老师",
        "@同桌",
        "@甲老师 谢谢",
        "@甲老师谢谢老师",
        "@甲助教谢谢助教",
        "@甲老师，第12题怎么选？",
    ] {
        assert!(!teacher_reminder(text), "{text}");
    }
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut st = Settings::load(dir.path());
    st.values.insert("local_intent_enabled".into(), true.into());
    let at = "2026-12-01T10:00:00+09:00";
    let now = answer_autopilot::cursor::ledger::event_timestamp(at).unwrap();
    let add = |store: &mut Store, student: &str, kind: &str, text: &str, time: f64| {
        record_student(
            store.connection_mut(),
            &msg("测试", student, kind, text),
            true,
            time,
            at,
        )
        .unwrap()
        .0
    };
    let row = |store: &Store, id| {
        rows(
            store.connection(),
            "SELECT * FROM questions WHERE id=?",
            [id],
        )
        .unwrap()
        .pop()
        .unwrap()
    };
    for (student, kind, body) in [
        ("学生甲", "text", "请帮忙讲解这句话"),
        ("学生乙", "image", ""),
    ] {
        let id = add(&mut store, student, kind, body, now);
        assert_eq!(
            add(&mut store, student, "text", "@甲老师 ＠乙老师", now + 60.),
            id
        );
        assert_eq!(row(&store, id)["updated_at"], now);
        store
            .connection()
            .execute("UPDATE questions SET status='READY' WHERE id=?", [id])
            .unwrap();
        let mut current = row(&store, id);
        let evidence =
            question_context::before_photo_reviews(&store, &current, "老师", 1500).unwrap();
        let mut q = json!({"id":id,"parts":evidence.parts,"history":evidence.history,"image_catalog":evidence.catalog});
        assert!(matches!(
            worker::begin(&mut store, &st, &mut current, &mut q, &thanks, now + 130.).unwrap(),
            worker::IntakeOutcome::Plan
        ));
        assert_eq!(q["parts"].as_array().unwrap().len(), 1);
        assert_eq!(q["parts"][0]["text"], body);
        assert_eq!(q["intent"]["action"], "PLAN");
        if kind == "image" {
            assert_eq!(q["parts"][0]["image_path"], "thumbs/synthetic_page.jpg");
        }
    }
    let id = add(&mut store, "学生丙", "text", "请讲第21题", now);
    let mut teacher = TeacherMemory::default();
    teacher
        .reply(
            store.connection(),
            "测试",
            "＠学生丙 稍等",
            &Value::Null,
            None,
            now + 1.,
            at,
        )
        .unwrap();
    assert_eq!(row(&store, id)["ack_state"], "SENT");
    assert_eq!(add(&mut store, "学生丙", "text", "＠甲老师", now + 15.), id);
    teacher
        .reply(
            store.connection(),
            "测试",
            "＠学生丙 这里应当用过去分词。",
            &Value::Null,
            None,
            now + 20.,
            at,
        )
        .unwrap();
    assert_eq!(row(&store, id)["status"], "HUMAN");
    let waiting = add(&mut store, "学生丙", "text", "＠甲老师", now + 21.);
    assert_ne!(waiting, id);
    assert_eq!(row(&store, waiting)["status"], "IGNORED");
    assert!(
        row(&store, waiting)["reason"]
            .as_str()
            .unwrap()
            .contains("未定位")
    );
    assert_eq!(
        add(&mut store, "学生丙", "text", "＠乙老师", now + 22.),
        waiting
    );
    assert_eq!(
        add(&mut store, "学生丙", "text", "请看另一题", now + 23.),
        waiting
    );
    assert_eq!(row(&store, waiting)["status"], "COLLECTING");
    assert_eq!(row(&store, waiting)["updated_at"], now + 23.);
    for status in ["ANSWERED", "SENDING"] {
        store
            .connection()
            .execute(
                "UPDATE questions SET status=?,answer='已拟好的讲解',sent_segments=1 WHERE id=?",
                params![status, waiting],
            )
            .unwrap();
        store
            .put(&format!("incomplete:{waiting}"), &true.into())
            .unwrap();
        let before = row(&store, waiting);
        assert_eq!(
            add(&mut store, "学生丙", "text", "＠乙老师", now + 25.),
            waiting
        );
        assert_eq!(row(&store, waiting), before);
        assert_eq!(store.get(&format!("review:{waiting}")).unwrap(), None);
        assert_eq!(store.get(&format!("interrupt:{waiting}")).unwrap(), None);
    }
    for status in ["SENT", "SKIPPED", "IGNORED"] {
        let student = format!("同学{status}");
        let before = add(&mut store, &student, "text", "旧消息", now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status=?,reason='致谢或结束' WHERE id=?",
                params![status, before],
            )
            .unwrap();
        let waiting = add(&mut store, &student, "text", "＠乙老师", now + 30.);
        assert_ne!(before, waiting);
        assert_eq!(row(&store, before)["status"], status);
        assert_eq!(
            row(&store, waiting)["reason"],
            "仅提醒老师，未定位到该学生的未答题"
        );
    }
    // Neither an older open ticket hidden by a later unrelated conversation nor an anonymous
    // original, another student's request, or the namesake's other group proves ownership.
    let older = add(&mut store, "学生丁", "text", "帮我看第17题", now);
    store.connection().execute("INSERT INTO questions(group_name,student,status,created_at,updated_at,reason) VALUES('测试','学生丁','IGNORED',?,?,'无关消息')",params![at,now+1.]).unwrap();
    store.connection().execute("INSERT INTO messages(group_name,side,sender,kind,text,image_path,role) VALUES('测试','left','','image','题面','original.png','unattributed')",[]).unwrap();
    let elsewhere = record_student(
        store.connection_mut(),
        &msg("另群", "学生戊", "text", "请讲解第22题"),
        true,
        now,
        at,
    )
    .unwrap()
    .0;
    for student in ["学生丁", "学生戊"] {
        let reminder = add(&mut store, student, "text", "＠乙老师", now + 3.);
        assert_ne!(reminder, older);
        assert_ne!(reminder, elsewhere);
        assert_eq!(
            row(&store, reminder)["reason"],
            "仅提醒老师，未定位到该学生的未答题"
        );
    }
    let anonymous: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM messages WHERE role='unattributed' AND question_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(anonymous, 1);
    // An old mistaken classification can be recovered only from the ticket's own request
    // before any substantive answer, confirmed delivery, withdrawal or later conversation.
    for (student, response, delivery) in [
        ("待解", "稍等", ""),
        ("人工已解", "选B", ""),
        ("已送达", "", "ledger"),
        ("已归档送达", "", "archive"),
        ("途中", "", "pending"),
        ("已懂", "", "thanks"),
        ("已撤回", "", "recall"),
        ("已过期", "", "expired"),
        ("后续闲聊", "", "chat"),
    ] {
        let id = add(&mut store, student, "image", "原始试卷", now);
        add(&mut store, student, "text", "请帮我讲解第18题", now + 1.);
        if matches!(delivery, "thanks" | "chat") {
            add(
                &mut store,
                student,
                "text",
                if delivery == "thanks" {
                    "谢谢老师，已经懂了"
                } else {
                    "周末见"
                },
                now + 2.,
            );
        }
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        if !response.is_empty() {
            store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text',?,'human',?)",params![response,at]).unwrap();
        }
        match delivery {
            "ledger" => {
                store.put("send_ledger:测试",&json!([{"kind":"answer","question_id":id,"index":0,"text":"第18题选B","at":at}])).unwrap();
            }
            "archive" => {
                store
                    .put(
                        &format!("sent_answer_receipts:测试:{id}"),
                        &json!([{"kind":"answer","text":"第18题选B"}]),
                    )
                    .unwrap();
            }
            "pending" => {
                store
                    .put(
                        &format!("delivery_pending:{id}"),
                        &json!({"kind":"answer","phase":"submitting"}),
                    )
                    .unwrap();
            }
            "recall" => {
                store.connection().execute("UPDATE messages SET role='recalled',question_id=NULL WHERE question_id=? AND kind='text'",[id]).unwrap();
            }
            _ => {}
        }
        let reminder = add(
            &mut store,
            student,
            "text",
            "＠乙老师",
            now + if delivery == "expired" { 90000. } else { 60. },
        );
        if student == "待解" {
            assert_eq!(reminder, id);
            assert_eq!(row(&store, id)["status"], "READY");
            assert_eq!(row(&store, id)["updated_at"], now + 1.);
        } else {
            assert_ne!(reminder, id, "{student}");
            assert_eq!(row(&store, id)["status"], "IGNORED");
        }
    }
    for status in ["ANSWERED", "SENDING"] {
        let id = add(&mut store, status, "text", "请讲解第12题", now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status=? WHERE id=?",
                params![status, id],
            )
            .unwrap();
        assert_eq!(
            add(&mut store, status, "text", "＠甲老师", now + 90000.),
            id
        );
        assert_eq!(row(&store, id)["status"], status);
        assert_eq!(row(&store, id)["updated_at"], now);
    }
    let photo = dir.path().join("synthetic.png");
    image::RgbImage::new(12, 12).save(&photo).unwrap();
    for (student, words) in [
        ("询问甲", "老师第18题怎么定位"),
        ("询问乙", "第18题是不是不用翻译全文？"),
        ("询问丙", "请讲第18题"),
    ] {
        let id = add(&mut store, student, "text", words, now);
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        assert_eq!(
            add(&mut store, student, "text", "＠乙老师", now + 5.),
            id,
            "{words}"
        );
        assert_eq!(row(&store, id)["status"], "READY");
    }
    for (student, words, expected) in [
        ("看这题", "还有这一题", true),
        ("撤销请求", "这个不用讲", false),
        ("缺照片", "还有这一题", false),
        ("多收件人", "还有这一题", false),
    ] {
        let id = add(&mut store, student, "image", "题面", now);
        if student != "缺照片" {
            store
                .connection()
                .execute(
                    "UPDATE messages SET image_path=? WHERE question_id=?",
                    params![photo.to_str(), id],
                )
                .unwrap();
        }
        add(&mut store, student, "text", words, now + 1.);
        store
            .connection()
            .execute(
                "UPDATE questions SET status='IGNORED',reason='致谢或结束' WHERE id=?",
                [id],
            )
            .unwrap();
        let other = add(&mut store, "另一同学", "text", "请讲解第15题", now + 2.);
        let addressed = if student == "多收件人" {
            "＠另一同学 ＠多收件人 选B"
        } else {
            "＠另一同学 选B"
        };
        store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text',?,'human',?)",params![addressed,at]).unwrap();
        store.connection().execute("INSERT INTO messages(group_name,side,kind,text,role,seen_at) VALUES('测试','right','text','接下来看第15题','self',?)",[at]).unwrap();
        store
            .put(
                "send_ledger:测试",
                &json!([{"question_id":other,"kind":"answer","text":"接下来看第15题","at":at}]),
            )
            .unwrap();
        let actual = add(&mut store, student, "text", "＠乙老师", now + 5.);
        assert_eq!(actual == id, expected, "{student}");
        if expected {
            let mut current = row(&store, id);
            let evidence =
                question_context::before_photo_reviews(&store, &current, "老师", 1500).unwrap();
            let mut q = json!({"id":id,"parts":evidence.parts,"history":evidence.history,"image_catalog":evidence.catalog});
            assert!(matches!(
                worker::begin(&mut store, &st, &mut current, &mut q, &thanks, now + 6.).unwrap(),
                worker::IntakeOutcome::Plan
            ));
            assert_eq!(q["intent"]["action"], "PLAN");
            assert_eq!(q["parts"][0]["image_path"], photo.to_str().unwrap());
        }
    }
}

#[test]
fn fs_ticket_001_consecutive_messages_merge_and_isolate_across_students_and_groups() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (q1, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-001"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    let (q1_followup, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "老师帮我讲一下第24题"),
        false,
        1015.0,
        "2026-12-01T10:00:15+09:00",
    )
    .unwrap();
    assert_eq!(
        q1, q1_followup,
        "same student consecutive messages must merge"
    );

    // Different student in same group gets a distinct ticket.
    let (q2, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "我也想问第24题"),
        false,
        1020.0,
        "2026-12-01T10:00:20+09:00",
    )
    .unwrap();
    assert_ne!(q1, q2);

    // Same student name in a different group must never link to the first group's ticket.
    let (q3, _) = record_student(
        store.connection_mut(),
        &msg("测试2群", "学生甲", "text", "老师第24题"),
        false,
        1025.0,
        "2026-12-01T10:00:25+09:00",
    )
    .unwrap();
    assert_ne!(q1, q3);
}

#[test]
fn fs_ticket_047_adjacent_sender_variant() {
    use serde_json::json;

    const GROUP: &str = "合成群";
    const AT: &str = "2026-01-15T10:00:00+09:00";
    const NEXT_READ: &str = "2026-01-15T10:00:01+09:00";

    fn history_at(
        store: &Store,
        group: &str,
        name: &str,
        messages: usize,
        status: &str,
        day: usize,
    ) {
        if messages == 0 {
            return;
        }
        let db = store.connection();
        db.execute(
            "INSERT INTO questions(group_name,student,status,created_at) VALUES(?,?,?,?)",
            params![
                group,
                name,
                status,
                format!("2026-01-{day:02}T12:00:00+09:00")
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        for second in 0..messages {
            db.execute(
                "INSERT INTO messages(group_name,sender,side,role,kind,text,question_id,seen_at)
                 VALUES(?,?,'left','student','text','早先的练习',?,?)",
                params![
                    group,
                    name,
                    id,
                    format!("2026-01-{day:02}T12:00:{second:02}+09:00")
                ],
            )
            .unwrap();
        }
    }
    fn fixture(owner: &str, count: usize, other: &str, rare: usize, other_status: &str) -> Store {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        history_at(&store, GROUP, owner, count, "SENT", 2);
        history_at(&store, GROUP, other, rare, other_status, 3);
        store
    }
    fn post(store: &mut Store, sender: &str, kind: &str, text: &str, at: &str) -> i64 {
        let time = chrono::DateTime::parse_from_rfc3339(at)
            .unwrap()
            .timestamp() as f64;
        record_student(
            store.connection_mut(),
            &msg(GROUP, sender, kind, text),
            true,
            time,
            at,
        )
        .unwrap()
        .0
    }

    let mut store = fixture("甲", 16, "甲Q", 2, "IGNORED");
    history_at(&store, GROUP, "丙", 1, "SENT", 4); // before both spellings
    for day in 4..7 {
        history_at(&store, GROUP, "甲", 1, "SENT", day);
        history_at(&store, GROUP, "甲Q", 1, "ANSWERED", day);
    }
    history_at(&store, GROUP, "丙", 1, "SENT", 6); // after both spellings
    store
        .connection()
        .execute(
            "UPDATE messages SET seen_at='2026-01-02T12:00:00+09:00'
        WHERE seen_at LIKE '2026-01-02%'",
            [],
        )
        .unwrap();
    history_at(&store, GROUP, "甲Q", 2, "IGNORED", 3); // repeats on the same two independent screens
    let first = post(&mut store, "甲", "text", "请讲这份练习。", AT);
    assert_eq!(post(&mut store, "甲Q", "image", "合成选项页", AT), first);
    assert_eq!(post(&mut store, "甲", "image", "合成文章页", AT), first);
    let sources = rows(
        store.connection(),
        "SELECT m.sender,m.text,q.student FROM messages m JOIN questions q ON q.id=m.question_id
         WHERE m.seen_at=? ORDER BY m.id",
        [AT],
    )
    .unwrap();
    assert_eq!(
        json!(sources),
        json!([
            {"sender":"甲","text":"请讲这份练习。","student":"甲"},
            {"sender":"甲Q","text":"合成选项页","student":"甲"},
            {"sender":"甲","text":"合成文章页","student":"甲"}
        ])
    );
    for _ in 0..3 {
        assert_eq!(post(&mut store, "甲Q", "image", "同批补页", AT), first);
    }

    // Workbench imports have no position on the screen. They neither break
    // adjacency nor count as independent observations of a rare name.
    let mut attachment = fixture("甲", 16, "甲Q", 2, "IGNORED");
    let qid = post(&mut attachment, "甲", "text", "请帮我看看。", AT);
    for time in ["2026-01-05T08:00:00+09:00", AT] {
        let db = attachment.connection();
        db.execute(
            "INSERT INTO messages(group_name,sender,side,role,kind,question_id,seen_at)
             VALUES(?,'甲Q','left','student','image',2,?)",
            params![GROUP, time],
        )
        .unwrap();
        attachment
            .put(
                &format!("cache_photo_part:{}", db.last_insert_rowid()),
                &json!(true),
            )
            .unwrap();
    }
    assert_eq!(post(&mut attachment, "甲Q", "image", "合成新图", AT), qid);
    attachment
        .connection()
        .execute("UPDATE questions SET status='READY' WHERE id=2", [])
        .unwrap();
    assert_eq!(
        post(&mut attachment, "甲Q", "image", "本人的独立补图", AT),
        2
    );
    let mut same_second = fixture("甲", 16, "甲Q", 2, "IGNORED");
    let own = post(&mut same_second, "甲Q", "text", "帮我看第一题", AT);
    post(&mut same_second, "丙", "text", "另一份题", AT);
    let other = post(&mut same_second, "甲", "text", "帮我看第三题", AT);
    assert_ne!(own, other);
    assert_eq!(
        post(&mut same_second, "甲Q", "image", "第一题附图", AT),
        own
    );
    assert_eq!(
        post(&mut same_second, "甲", "image", "第三题附图", NEXT_READ),
        other
    );
    assert_eq!(
        post(&mut same_second, "甲Q", "image", "第一题续页", NEXT_READ),
        own
    );
    let later = "2026-01-15T10:00:02+09:00";
    same_second
        .connection()
        .execute(
            "UPDATE questions SET status='ANSWERED', answer='之前的合成答案' WHERE id=?",
            [own],
        )
        .unwrap();
    assert_eq!(
        post(&mut same_second, "甲", "image", "第三题末页", later),
        other
    );
    assert_eq!(
        post(&mut same_second, "甲Q", "image", "第一题末页", later),
        own
    );
    let restored = rows(
        same_second.connection(),
        "SELECT status,answer FROM questions WHERE id=?",
        [own],
    )
    .unwrap();
    assert_eq!(restored[0]["status"], "COLLECTING");
    assert!(restored[0]["answer"].is_null());
    // The other student's original same-second ticket has since been sent.
    // A new adjacent ticket must not steal the outstanding student's upload.
    for pending in ["", "已生成的合成答案"] {
        same_second
            .connection()
            .execute(
                "UPDATE questions SET status='SENT' WHERE student='甲' AND status='COLLECTING'",
                [],
            )
            .unwrap();
        same_second
            .connection()
            .execute(
                "UPDATE questions SET status='ANSWERED',answer=? WHERE id=?",
                params![pending, own],
            )
            .unwrap();
        let time = if pending.is_empty() {
            "2026-01-15T10:00:03+09:00"
        } else {
            "2026-01-15T10:00:04+09:00"
        };
        let fresh = post(&mut same_second, "甲", "text", "另外一套合成练习", time);
        assert_ne!(fresh, other);
        assert_eq!(
            post(&mut same_second, "甲Q", "image", "补充练习", time),
            own
        );
    }

    for (owner, count, incoming, other_count, status, merge) in [
        ("甲", 2, "甲Q", 2, "IGNORED", false), // similar frequency
        ("甲", 5, "甲Q", 2, "IGNORED", false), // below 3:1 even after the first bubble
        ("甲", 6, "甲Q", 2, "IGNORED", true),
        ("甲", 16, "甲Q", 3, "IGNORED", false), // no longer rare
        ("甲", 2, "甲Q", 0, "IGNORED", false),  // too little independent history
        ("松河", 3, "松青河", 0, "IGNORED", true), // one inserted Unicode character
        ("甲Q", 2, "甲", 16, "IGNORED", true),  // the rare spelling owns the open ticket
        ("甲", 16, "乙", 2, "IGNORED", false),
        ("甲", 16, "甲QR", 2, "IGNORED", false),
        ("甲", 16, "甲Q", 2, "SENT", false), // independent answers to both spellings
        ("甲", 16, "甲Q", 2, "READY", false),
        ("甲", 16, "甲Q", 2, "COLLECTING", false),
        ("甲", 16, "甲Q", 2, "ANSWERING", false),
        ("甲", 16, "甲Q", 2, "SENDING", false),
    ] {
        let mut store = fixture(owner, count, incoming, other_count, status);
        let first = post(&mut store, owner, "text", "请看看这一页。", AT);
        let second = post(&mut store, incoming, "image", "合成题页", AT);
        assert_eq!(
            first == second,
            merge,
            "{owner}/{incoming} {count}/{other_count} {status}"
        );
    }

    for barrier in [
        "next read",
        "other student",
        "teacher",
        "already ready",
        "other group history",
    ] {
        let mut store = if barrier == "other group history" {
            let store = fixture("甲", 0, "甲Q", 0, "IGNORED");
            history_at(&store, "另一合成群", "甲", 16, "SENT", 2);
            store
        } else {
            fixture("甲", 16, "甲Q", 2, "IGNORED")
        };
        let first = post(&mut store, "甲", "text", "请看看这一页。", AT);
        match barrier {
            "other student" => {
                post(&mut store, "丙", "text", "另一份材料。", AT);
            }
            "teacher" => {
                store
                    .connection()
                    .execute(
                        "INSERT INTO messages(group_name,side,role,kind,seen_at)
                    VALUES(?,'right','human','text',?)",
                        params![GROUP, AT],
                    )
                    .unwrap();
            }
            "already ready" => {
                store
                    .connection()
                    .execute("UPDATE questions SET status='READY' WHERE id=?", [first])
                    .unwrap();
            }
            _ => {}
        }
        let at = if barrier == "next read" {
            NEXT_READ
        } else {
            AT
        };
        assert_ne!(
            post(&mut store, "甲Q", "image", "合成题页", at),
            first,
            "{barrier}"
        );
    }
}

#[test]
fn fs_ticket_002_supplement_during_answering_resets_stale_plan_while_bare_ack_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "帮看阅读A篇"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();

    // Simulate ticket already answered before delivery starts.
    store
        .connection()
        .execute(
            "UPDATE questions SET status='ANSWERED', kind='阅读理解', answer='旧讲解', plan='[{\"type\":\"阅读理解\"}]', sent_segments=0 WHERE id=?",
            [qid],
        )
        .unwrap();

    // Bare acknowledgement must not reset the answered ticket.
    let (qid_ack, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "好的谢谢老师"),
        false,
        1050.0,
        "2026-12-01T10:00:50+09:00",
    )
    .unwrap();
    assert_eq!(qid_ack, qid);
    let status: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [qid], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "ANSWERED");

    // Supplementing a new photo before send starts must reset back to COLLECTING and clear stale draft/plan.
    let (qid_img, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-002"),
        false,
        1080.0,
        "2026-12-01T10:01:20+09:00",
    )
    .unwrap();
    assert_eq!(qid_img, qid);
    let row = rows(
        store.connection(),
        "SELECT status, kind, answer, plan FROM questions WHERE id=?",
        [qid],
    )
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(row["status"], "COLLECTING");
    assert!(row["kind"].is_null());
    assert!(row["answer"].is_null());
    assert!(row["plan"].is_null());
}

#[test]
fn fs_ticket_003_local_intent_queues_text_review_without_discarding_in_progress_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-001"),
        true,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute("UPDATE questions SET status='ANSWERING' WHERE id=?", [qid])
        .unwrap();

    // When local_intent=true, a text message arriving while ANSWERING queues review:{id} instead of clobbering status.
    let (qid_rev, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "顺便也看下第25题"),
        true,
        1030.0,
        "2026-12-01T10:00:30+09:00",
    )
    .unwrap();
    assert_eq!(qid_rev, qid);
    let status: String = store
        .connection()
        .query_row("SELECT status FROM questions WHERE id=?", [qid], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "ANSWERING");
    assert_eq!(
        store.get(&format!("review:{qid}")).unwrap(),
        Some(json!(["顺便也看下第25题"]))
    );
}

#[test]
fn fs_ticket_004_mid_send_supplement_interrupts_only_incomplete_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "只发了题号没发图"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute("UPDATE questions SET status='SENDING' WHERE id=?", [qid])
        .unwrap();
    store
        .put(&format!("incomplete:{qid}"), &json!(true))
        .unwrap();

    // Student sends the missing photo mid-delivery -> sets interrupt:{id} on the same ticket.
    let (qid_supp, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-hash-missing-page"),
        false,
        1120.0,
        "2026-12-01T10:02:00+09:00",
    )
    .unwrap();
    assert_eq!(qid_supp, qid);
    assert!(store.get(&format!("interrupt:{qid}")).unwrap().is_some());

    // If a SENDING ticket is NOT marked incomplete, a new message starts a new follow-up ticket cleanly.
    let (qid_complete, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "完整题面"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENDING' WHERE id=?",
            [qid_complete],
        )
        .unwrap();
    let (qid_new, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生乙", "text", "另外再问一道作文"),
        false,
        1150.0,
        "2026-12-01T10:02:30+09:00",
    )
    .unwrap();
    assert_ne!(qid_new, qid_complete);
}

#[test]
fn fs_ticket_005_marks_confirmation_reopens_waiting_ticket_but_doubt_starts_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();

    let (qid, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "image", "img-marks"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENT', kind='确认批改', sent_segments=1 WHERE id=?",
            [qid],
        )
        .unwrap();

    // Doubtful reply ("还没改") must NOT blindly reopen as marks_confirmed.
    let (qid_doubt, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生甲", "text", "还没对答案呢"),
        false,
        1200.0,
        "2026-12-01T10:03:20+09:00",
    )
    .unwrap();
    assert_ne!(qid_doubt, qid);

    // Clean confirmation on a separate student's 确认批改 ticket reopens and marks confirmed.
    let (qid2, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生丙", "image", "img-marks-2"),
        false,
        1000.0,
        "2026-12-01T10:00:00+09:00",
    )
    .unwrap();
    store
        .connection()
        .execute(
            "UPDATE questions SET status='SENT', kind='确认批改', sent_segments=1 WHERE id=?",
            params![qid2],
        )
        .unwrap();
    let (qid2_confirm, _) = record_student(
        store.connection_mut(),
        &msg("测试", "学生丙", "text", "对，是改好了的"),
        false,
        1250.0,
        "2026-12-01T10:04:10+09:00",
    )
    .unwrap();
    assert_eq!(qid2_confirm, qid2);
    assert_eq!(
        store.get(&format!("marks_confirmed:{qid2}")).unwrap(),
        Some(json!(true))
    );
}

#[test]
fn fs_ticket_016_photo_only_nickname_is_an_identifier_not_student_words() {
    // A synthetic nickname that reads like a sentence when printed as `学生：<nickname>`.
    let nickname = "我从不撒谎";
    let photo = |id: i64| {
        json!({"id":id,"kind":"image","role":"student","question_id":2,
            "text":"32. How does the author account for airships' return?\nA. By listing advantages."})
    };
    let mut q = json!({
        "id": 2,
        "student": nickname,
        "parts": [photo(21), photo(22)],
        "history": [{
            "id": 1, "status": "SENT", "kind": "阅读理解", "summary": "31 A",
            "answer": "同学，31 题看尾段。", "parts": [photo(11)]
        }]
    });
    let task = json!({"type":"阅读理解","targets":"全部","images":[]});
    let identity = answer_autopilot::brain::student_identity(nickname);
    assert!(identity.contains("不是学生说的话"));

    let old_dialogue_line = format!("学生：{nickname}");
    let current = turns::current_words(&q, &task, &[], false, 1);
    assert_eq!(current.lines().next(), Some(identity.as_str()));
    assert!(!current.contains(&old_dialogue_line), "{current}");
    assert!(!current.contains("[学生文字"), "{current}");

    let history = turns::history(&q, &task, &[], false, false, 1, false);
    let asked = history[0]["content"].as_str().unwrap();
    assert_eq!(asked.lines().next(), Some(identity.as_str()));
    assert!(!asked.contains(&old_dialogue_line), "{asked}");

    // Planning material built without an image catalog uses the same label.
    q.as_object_mut().unwrap().remove("history");
    let planning = answer_autopilot::materials::material(&q, None, &json!({})).unwrap();
    assert!(planning.contains(&identity), "{planning}");
    assert!(!planning.contains(&old_dialogue_line), "{planning}");
}

#[test]
fn fs_ticket_036_quoted_method_followup_is_answered_once() {
    use answer_autopilot::planning::quoted::rules;
    // AA-057, tickets 513 and 529: the student quoted the last reply and asked about a course
    // method. The plan had one method task for it; the local reading called the message a general
    // grammar rule, a second task was added for the same words, and it was answered twice.
    let ask = |parts: Vec<(i64, &str, bool)>| {
        let parts = parts
            .into_iter()
            .map(|(id, words, quoted)| {
                let mut part = json!({"id":id,"kind":"text","role":"student","text":words,"student_text":words});
                if quoted {
                    part["quoted"] = json!({"source":"answer","question_id":1,
                        "text":"结构一致先看句式接不接得上。"});
                }
                part
            })
            .collect::<Vec<_>>();
        json!({"parts":parts,"intent":{"reading":{"part_roles":{"11":"general_rule"}}}})
    };
    let method = |material: &str| {
        vec![
            json!({"type":"客观题方法","material":material,"targets":"全部","images":[],
            "focus":"学生追问这个方法在做题时怎么起作用"}),
        ]
    };
    let extra = |tasks: &[Value]| tasks.iter().filter(|t| t["quoted_rule"] == 11).count();
    for (words, mention) in [
        (
            "结构一致好像筛不掉什么选项，是不是只有主语一致和时态一致才管用？",
            false,
        ),
        ("找动词定位有时候来不及怎么办？是不是还得把整句看完。", true),
    ] {
        let mut parts = vec![(11, words, true)];
        if mention {
            parts.push((12, "@答疑助教老师", false));
        }
        let q = ask(parts);
        let tasks = rules(
            &q,
            method("七选五三一致中结构一致的筛选作用（承接此前方法讲解）"),
        )
        .unwrap();
        assert_eq!(tasks.len(), 1, "{words}: {tasks:?}");
        assert_eq!(tasks[0]["type"], "客观题方法", "{words}");
        // A rule task kept from an earlier round of planning is dropped as well.
        let mut again = method("七选五三一致中结构一致的筛选作用");
        again.push(
            json!({"type":"其他英语问题","material":words,"focus":words,"targets":"全部",
            "images":[],"quoted_rule":11}),
        );
        let tasks = rules(&q, again).unwrap();
        assert_eq!((tasks.len(), extra(&tasks)), (1, 0), "{words}: {tasks:?}");
    }
    // A question typed straight after the mention is the one question all the same.
    let glued = ask(vec![(
        11,
        "@答疑助教老师找动词定位有时候来不及怎么办",
        true,
    )]);
    let tasks = rules(&glued, method("阅读定位：找不到动词时怎么办")).unwrap();
    assert_eq!((tasks.len(), extra(&tasks)), (1, 0), "{tasks:?}");
    // A grammar rule the method task does not answer still gets its own task.
    let grammar = "那定语从句是不是都要有先行词？";
    let tasks = rules(&ask(vec![(11, grammar, true)]), method("三化法怎么用")).unwrap();
    assert_eq!(extra(&tasks), 1, "{tasks:?}");
    // So does the quoted rule beside a second message with words of its own.
    let two = ask(vec![
        (11, "找动词定位有时候来不及怎么办？", true),
        (12, "@答疑助教老师另外三化法怎么用", false),
    ]);
    let tasks = rules(&two, method("三化法怎么用")).unwrap();
    assert_eq!(extra(&tasks), 1, "{tasks:?}");
    // Beside other words the old test stands: the plan's method must be named in the message,
    // and a method's name that holds a grammar word ("主语一致") is still that method's name.
    let named = ask(vec![
        (11, "主语一致怎么用", true),
        (12, "另外三化法怎么用", false),
    ]);
    let tasks = rules(&named, method("主语一致（七选五）")).unwrap();
    assert_eq!(extra(&tasks), 0, "{tasks:?}");
    // And when the plan answers something other than one method question.
    let reading =
        vec![json!({"type":"阅读理解","material":"A篇","targets":"全部","images":[],"focus":""})];
    let tasks = rules(
        &ask(vec![(11, "找动词定位有时候来不及怎么办？", true)]),
        reading,
    )
    .unwrap();
    assert_eq!(extra(&tasks), 1, "{tasks:?}");
}

#[test]
fn fs_ticket_037_course_rule_of_thumb_is_a_method_question_and_is_not_denied() {
    use answer_autopilot::model_prompts::{AnswerPrompts, CLASSIFY};
    use answer_autopilot::planning::{clean_tasks, route};
    // AA-058, ticket 523: asked which words must follow something negative, as "instead" was
    // said to, the plan made it a vocabulary question, the reply was written without the course
    // material and said there was no such rule. The student wrote back that it was taught so.
    for words in [
        "老师，像instead这种前面必须跟贬义的词还有哪些",
        "学生问 instead 前面是不是必须跟贬义词",
        "课上说instead前面一般跟的是贬义，为什么",
        "however后面一般接褒义吗",
        "褒贬一致具体怎么判断",
        "三一致的顺序是什么",
        "同源替换找不到原词怎么办",
        "课上提到的并列删除是什么意思",
    ] {
        assert_eq!(route("其他英语问题", words, None), "客观题方法", "{words}");
    }
    // Word meaning, word formation and grammar stay where they were.
    for words in [
        "stubborn是褒义还是贬义",
        "这个词前面加un-就变成贬义了吗",
        "定语从句是不是都要有先行词",
        "宾语从句的时态一致怎么判断",
        "instead和instead of有什么区别",
        "瞻前顾后用英语怎么说",
        "ambitious以前是贬义现在是褒义吗",
        "proud最后是褒义还是贬义",
        "aggressive之前是贬义词吗",
        "前面是褒义，这个空为什么选贬义词",
        "这道题能用同源替换吗",
    ] {
        assert_eq!(
            route("其他英语问题", words, None),
            "其他英语问题",
            "{words}"
        );
    }
    // Only the catch-all type is moved; a question type the plan named is kept.
    assert_eq!(
        route("完形填空", "前面是褒义，这个空为什么选贬义词", None),
        "完形填空"
    );
    assert_eq!(route("语法填空", "褒贬一致具体怎么判断", None), "语法填空");
    let planned = json!([{"type":"其他英语问题","material":"instead 前后的褒贬搭配",
        "targets":"全部","images":[],
        "focus":"学生问 instead 前面是否必须跟贬义词，还有哪些词有这种要求。"}]);
    let tasks = clean_tasks(&planned, "其他英语问题", "全部", None);
    assert_eq!(tasks[0]["type"], "客观题方法", "{tasks:?}");
    assert!(CLASSIFY.contains("问课上讲的做题规律") && CLASSIFY.contains("没提题型也算"));
    // When such a question still reaches the general prompt, the reply explains the rule of
    // thumb and its limits instead of denying what was taught.
    let empty = tempfile::tempdir().unwrap();
    let mut prompts = AnswerPrompts::new(empty.path().into(), empty.path().into());
    let system = prompts.answer_system("其他英语问题", "").unwrap();
    assert!(
        system.contains("把它当作做题时缩小范围的经验来讲") && system.contains("去否定课上的讲法"),
    );
    let reading = prompts.answer_system("阅读理解", "").unwrap();
    assert!(!reading.contains("去否定课上的讲法"));
}

#[test]
fn fs_ticket_038_method_question_is_answered_from_the_module_that_defines_the_method() {
    use answer_autopilot::model_prompts::AnswerPrompts;
    use answer_autopilot::planning::{
        quoted::{method_module, skill_kind},
        route,
    };
    // AA-058, ticket 533: asked what a reading method heard in a listening lesson meant, the plan
    // made it a listening question. The listening material defines no method, so the reply
    // could not say what the method was and spoke of the material's internal state instead.
    assert_eq!(
        route("听力", "没上过听力课，想知道并列删除是什么意思", None),
        "客观题方法"
    );
    // Ticket 537: the same question put in the student's own words, without the method's name.
    let described = "听力选项里的并列项直接排除，是哪个方法";
    assert_eq!(route("听力", described, None), "客观题方法");
    assert_eq!(
        route("其他英语问题", "例子都不是答案吗", None),
        "客观题方法"
    );
    // A grammar question that happens to hold both halves of a name is not one.
    assert_eq!(
        route("其他英语问题", "并列连词and前后要删除逗号吗", None),
        "其他英语问题"
    );
    // A numbered listening question, and one that names no method, stay listening questions.
    assert_eq!(route("听力", "听力第16题能用同源替换吗", None), "听力");
    assert_eq!(route("听力", "这道听力题能用同源替换吗", None), "听力");
    assert_eq!(route("听力", "听力怎么练才能听清数字", None), "听力");
    let method = |material: &str, focus: &str| json!({"type":"客观题方法","material":material,"targets":"全部","images":[],"focus":focus});
    for (material, focus, module) in [
        ("并列删除", "想知道并列删除是什么意思", "阅读理解"),
        ("听力方法：并列项能否排除", described, "阅读理解"),
        ("七选五整体做题思路", "三一致的顺序", "七选五"),
        ("完形的瞻前顾后", "", "完形填空"),
        ("instead 前后的褒贬搭配", "", ""),
        (
            "instead 前后的褒贬搭配",
            "学生问 instead 前面是否必须跟贬义词",
            "七选五",
        ),
        ("阅读和七选五的方法区别", "", ""),
    ] {
        let task = method(material, focus);
        assert_eq!(method_module(&task), module, "{material}");
        let files = if module.is_empty() {
            "客观题方法"
        } else {
            module
        };
        assert_eq!(skill_kind(&task), files, "{material}");
    }
    // A method question about a named passage keeps that passage's type; other types keep theirs.
    assert_eq!(skill_kind(&method("A篇应用文第1题的定位", "")), "阅读理解");
    let listening = json!({"type":"听力","material":"并列删除","focus":""});
    assert_eq!(
        (method_module(&listening), skill_kind(&listening)),
        ("", "听力")
    );
    // The prompt then carries the module that defines the method, not the listening one.
    let course = tempfile::tempdir().unwrap();
    let references = course.path().join("gaokao-english/references");
    std::fs::create_dir_all(&references).unwrap();
    for (file, text) in [
        ("../SKILL.md", "技能总则"),
        ("delivery-contract.md", "交付约定"),
        ("reading-comprehension.md", "阅读模块：并列删除的定义"),
        ("router.md", "路由说明"),
        ("listening.md", "听力模块"),
    ] {
        std::fs::write(references.join(file), text).unwrap();
    }
    let mut prompts = AnswerPrompts::new(course.path().into(), course.path().into());
    let asked = method("并列删除", "想知道并列删除是什么意思");
    let system = prompts.answer_system(skill_kind(&asked), "").unwrap();
    assert!(
        system.contains("阅读模块：并列删除的定义") && !system.contains("听力模块"),
        "{system}"
    );
    let general = method("instead 前后的褒贬搭配", "");
    let general = prompts.answer_system(skill_kind(&general), "").unwrap();
    assert!(general.contains("路由说明") && !general.contains("阅读模块"));
    // Replies keep the material's internal wording to themselves. Ticket 537: the listening
    // material itself says to tell the student a part is not yet accepted, and a rule placed
    // before the material lost to it, so the rule now comes after.
    let rule = system.find("内部说法").unwrap();
    assert!(rule > system.find("阅读模块：并列删除的定义").unwrap());
    assert!(system[rule..].contains("不写进回复") && system[rule..].contains("不提资料的状态"));
    assert!(!system[..rule].contains("不写进回复"));
    let listening = prompts.answer_system("听力", "").unwrap();
    let rule = listening.find("内部说法").unwrap();
    assert!(rule > listening.find("听力模块").unwrap());
}

#[test]
fn fs_ticket_110_first_message_uses_no_other_name() {
    use answer_autopilot::segments::freeze_messages;
    // AA-173, tickets 681, 691 and 767: after "＠nickname " the answer model greeted the
    // student by the real name on the paper ("<name>同学，") or by a name it made up from
    // the nickname ("乙丙，" for 丙丙). Only "同学" and the nickname may address them.
    let one = |text: &str, prefix: &str| {
        freeze_messages(&[(false, text.to_owned())], prefix, 500).unwrap()[0].clone()
    };
    assert_eq!(
        one("合成名同学，这篇应用文先看格式。", "＠学生丙 "),
        "＠学生丙 同学，这篇应用文先看格式。"
    );
    assert_eq!(
        one("乙丙，这篇我先给结论，约13分。", "＠丙丙 "),
        "＠丙丙 这篇我先给结论，约13分。"
    );
    // A pixel identity has no nickname to keep; a copied name still goes.
    assert_eq!(one("合成名同学，先看第一段。", ""), "同学，先看第一段。");
    // Unchanged: the nickname itself, ordinary openings, and single-character nicknames.
    assert_eq!(
        one("学生丙同学，这篇七选五先扫选项。", "＠学生丙 "),
        "＠学生丙 同学，这篇七选五先扫选项。"
    );
    for (text, prefix) in [
        ("你说得对，这里该选B。", "＠丙丙 "),
        ("说得对，这里该选B。", "＠说说 "),
        ("高考，这类题先找主语。", "＠高 "),
        ("同学，这篇先看结构。", "＠丙丙 "),
    ] {
        assert_eq!(one(text, prefix), format!("{prefix}{text}"));
    }
    // A model essay that opens with a name keeps it.
    let essay = [(
        true,
        "合成名同学，你好！\nI am writing to ask...".to_owned(),
    )];
    assert_eq!(
        freeze_messages(&essay, "＠丙丙 ", 500).unwrap()[0],
        "＠丙丙 合成名同学，你好！\nI am writing to ask..."
    );
}

#[test]
fn fs_ticket_039_first_message_does_not_repeat_the_student_address() {
    use answer_autopilot::segments::freeze_messages;
    // AA-065, ticket 550: the answer model opened with "＠Name " itself, and the reply prefix
    // added another, so the group saw "＠Name ＠Name …". Tickets 247–543 opened "＠Name Name，…".
    let blocks = [
        (
            false,
            "＠学生甲 没有正文也没关系，我直接写一篇给你看。\n\n先说这篇怎么排。".to_owned(),
        ),
        (
            true,
            "Clara took a deep breath.\nToby was not alone.".to_owned(),
        ),
        (false, "＠学生甲 最后看结尾。".to_owned()),
    ];
    assert_eq!(
        freeze_messages(&blocks, "＠学生甲 ", 500).unwrap(),
        [
            "＠学生甲 没有正文也没关系，我直接写一篇给你看。",
            "先说这篇怎么排。",
            "Clara took a deep breath.\nToby was not alone.",
            "＠学生甲 最后看结尾。",
        ]
    );
    let blocks = [(
        false,
        "学生丙同学，这篇七选五先扫选项。\n36 先做。".to_owned(),
    )];
    assert_eq!(
        freeze_messages(&blocks, "＠学生丙 ", 500).unwrap(),
        ["＠学生丙 同学，这篇七选五先扫选项。", "36 先做。"]
    );
    let blocks = [(false, "学生丙，这篇想拿高分，关键在线索。".to_owned())];
    assert_eq!(
        freeze_messages(&blocks, "＠学生丙 ", 500).unwrap(),
        ["＠学生丙 这篇想拿高分，关键在线索。"]
    );
}
