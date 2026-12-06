#![cfg(all(windows, feature = "native-ocr"))]

use answer_autopilot::{
    answer_flow::{
        Review,
        prepare::{self, Plan},
    },
    config::Settings,
    store::Store,
};
use answer_vision::writing::binding::{missing_draft_request, units_to_tasks};
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn fs_ticket_014_writing_followup_distinguishes_guidance_from_missing_draft() {
    let settings_dir = tempfile::tempdir().unwrap();
    let cfg = Settings::load(settings_dir.path());
    let store = Store::open(Path::new(":memory:")).unwrap();

    let run = |words: &str, draft: Value| {
        let mut units = vec![json!({"kind":"读后续写","label":"读后续写·社区花园",
            "status":"pending","prompt":[[1,"整页"]],"draft":draft})];
        let tasks = units_to_tasks(&mut units, words, &2.into());
        let missing = if tasks.is_empty() {
            missing_draft_request(&units, words)
        } else {
            String::new()
        };
        let row = json!({"id":2,"status":"ANSWERING","kind":"读后续写","plan":tasks});
        let ctx = Review {
            cfg: &cfg,
            db: store.connection(),
            row: &row,
            index: 1,
            total: 1,
        };
        let mut q = json!({"id":2,"parts":[{"id":4,"question_id":2,"kind":"text","role":"student","text":words}],
            "image_catalog":[{"id":3,"question_id":1,"image_number":1,"kind":"image"}],
            "context_plan":{"catalog_ids":[3],"source_question_ids":[1,2],"scope":"specific",
                "writing_units":units,"writing_missing":missing}});
        prepare::bind(&ctx, &mut q).unwrap()
    };

    for words in [
        "老师，前面续写里的波折，设计的原则是什么？主角答应借出园艺工具可以当作解决方法吗？那这里的波折又该怎么去设计？",
        "老师，这篇续写里要怎样安排第二段的转折？",
        "老师，续写的情节设计有哪些原则？",
        "老师，前面的读后续写，这里能不能把人物改变主意作为解决办法？",
        "老师，可以讲一下这篇续写的构思吗？",
    ] {
        let Plan::Tasks { tasks, missing } = run(words, json!([])) else {
            panic!("续写构思应进入正常作答：{words}");
        };
        assert!(missing.is_empty());
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["type"], "读后续写");
        assert_eq!(tasks[0]["unit"]["prompt"], json!([[1, "整页"]]));
        assert_eq!(tasks[0]["unit"]["draft"], json!([]));
        assert_eq!(tasks[0]["images"], json!([1]));
        assert_eq!(tasks[0]["focus"], words);
    }

    let Plan::Reply(reply) = run("老师，请帮我批改这篇读后续写，我写了一个转折。", json!([]))
    else {
        panic!("只有题面且明确请求批改时应索要习作");
    };
    assert!(reply.contains("你写的那部分也发我一下"));

    let draft = json!([[2, "手写习作"]]);
    for words in [
        "老师，请帮我批改这篇读后续写。",
        "老师，请帮我批改这篇读后续写，看看第二段可以怎样衔接。",
    ] {
        let Plan::Tasks { tasks, missing } = run(words, draft.clone()) else {
            panic!("收到习作时应进入批改");
        };
        assert!(missing.is_empty());
        assert_eq!(tasks[0]["unit"]["draft"], draft);
        assert_eq!(tasks[0]["images"], json!([1, 2]));
    }
}

#[test]
fn fs_ticket_029_draft_cut_at_the_page_edge_asks_for_the_next_page() {
    // AA-051, ticket 462: the essay continued on the second sheet, but the reply said the
    // student had stopped after the opening and placed it in the lowest band.
    use answer_autopilot::model_prompts::AnswerPrompts;
    let empty = tempfile::tempdir().unwrap();
    let mut prompts = AnswerPrompts::new(empty.path().into(), empty.path().into());
    for kind in ["应用文", "读后续写"] {
        let system = prompts.answer_system(kind, "").unwrap();
        assert!(
            system.contains("习作写到照片或答题区底边就断开")
                && system.contains("已有后续页就接着读完再评")
                && system.contains("不给档次和分数，请学生把后面那一页也发来"),
            "{kind}"
        );
    }
}

#[test]
fn fs_ticket_033_continuation_seen_without_its_passage_asks_for_it() {
    // AA-055, ticket 489: only the answer sheet's last lines and the paragraph openings were sent;
    // the review said the passage was missing but never asked for it.
    use answer_autopilot::model_prompts::AnswerPrompts;
    let empty = tempfile::tempdir().unwrap();
    let mut prompts = AnswerPrompts::new(empty.path().into(), empty.path().into());
    let system = prompts.answer_system("读后续写", "").unwrap();
    assert!(
        system.contains("只看到答题纸上原文最后几句和两段开头")
            && system.contains("请学生把原文那一页发来")
            && system.contains("前面的消息里有原文就直接对照着讲，不要再要"),
    );
}

#[test]
fn fs_ticket_035_student_says_the_essay_ends_there() {
    // AA-056, ticket 514: asked for the page after "not only as a bookstore", the student said
    // "我写完了…没有后面了"; the next reply must judge the ending as written, not ask again.
    use answer_autopilot::model_prompts::AnswerPrompts;
    let empty = tempfile::tempdir().unwrap();
    let mut prompts = AnswerPrompts::new(empty.path().into(), empty.path().into());
    for kind in ["应用文", "读后续写"] {
        let system = prompts.answer_system(kind, "").unwrap();
        assert!(
            system.contains("学生已经说写完了、后面没有了，就按写到这里为止来评")
                && system.contains("不再要后面那一页"),
            "{kind}"
        );
    }
}
