use answer_autopilot::segments::*;
use serde_json::json;

#[test]
fn preserve_essay_lines_and_annotate_first_message_only() {
    let blocks =
        writing_blocks("批改。\n【范文开始】Dear Amy,\nThanks.\nLi Hua【范文结束】\n建议。");
    assert_eq!(blocks[1], (true, "Dear Amy,\nThanks.\nLi Hua".to_owned()));
    assert_eq!(
        freeze_messages(&blocks, "＠学生 ", 80).unwrap(),
        ["＠学生 批改。", "Dear Amy,\nThanks.\nLi Hua", "建议。"]
    );
}

#[test]
fn frozen_objective_tasks_preserve_paragraphs_even_with_writing_blocks() {
    let blocks = [
        (false, "先看57空。\n\n再看61空。".to_owned()),
        (true, "Dear Amy,\nThanks.\nLi Hua".to_owned()),
        (false, "最后看题干。\r\n再核原文。".to_owned()),
    ];
    assert_eq!(
        freeze_messages(&blocks, "＠学生 ", 3500).unwrap(),
        [
            "＠学生 先看57空。",
            "再看61空。",
            "Dear Amy,\nThanks.\nLi Hua",
            "最后看题干。",
            "再核原文。"
        ]
    );
}

#[test]
fn first_message_drops_the_address_the_model_already_wrote() {
    let first = |prefix: &str, body: &str| {
        freeze_messages(&[(false, body.to_owned())], prefix, 500).unwrap()[0].clone()
    };
    let cases = [
        ("＠学生甲 没有正文也没关系。", "＠学生甲 没有正文也没关系。"),
        (
            "＠学生甲 ＠学生甲 没有正文也没关系。",
            "＠学生甲 没有正文也没关系。",
        ),
        ("@学生甲 没有正文也没关系。", "＠学生甲 没有正文也没关系。"),
        ("＠学生甲同学，先看骨架。", "＠学生甲 同学，先看骨架。"),
        ("＠学生甲 同学，先看骨架。", "＠学生甲 同学，先看骨架。"),
        ("学生甲，这篇想拿高分。", "＠学生甲 这篇想拿高分。"),
        (
            "学生甲同学，这篇七选五先扫选项。",
            "＠学生甲 同学，这篇七选五先扫选项。",
        ),
        ("＠学生甲 学生甲，这篇想拿高分。", "＠学生甲 这篇想拿高分。"),
        ("＠学生甲，这篇想拿高分。", "＠学生甲 这篇想拿高分。"),
        ("＠学生甲：先看骨架。", "＠学生甲 先看骨架。"),
        ("＠学生甲，", "＠学生甲 ＠学生甲，"),
        // AA-173: a name made up from the nickname is not theirs to use.
        ("学生乙，这篇想拿高分。", "＠学生甲 这篇想拿高分。"),
        // Not an address: an unrelated word, the name inside the sentence, a bare mention.
        ("合成词，这篇想拿高分。", "＠学生甲 合成词，这篇想拿高分。"),
        ("＠学生甲乙 你好。", "＠学生甲 ＠学生甲乙 你好。"),
        ("这篇学生甲，写得不错。", "＠学生甲 这篇学生甲，写得不错。"),
        ("学生甲说得对。", "＠学生甲 学生甲说得对。"),
        ("＠学生甲", "＠学生甲 ＠学生甲"),
        ("学生甲，", "＠学生甲 学生甲，"),
    ];
    for (body, want) in cases {
        assert_eq!(first("＠学生甲 ", body), want, "{body}");
    }
    // A one-character or digit name only counts before "同学": "1，2 两题" is content.
    assert_eq!(
        first("＠1 ", "1，2 两题都看一下。"),
        "＠1 1，2 两题都看一下。"
    );
    assert_eq!(
        first("＠1 ", "1同学，你这个理解对了一半。"),
        "＠1 同学，你这个理解对了一半。"
    );
    assert_eq!(
        first("＠1 ", "＠1 同学，你这个理解对了一半。"),
        "＠1 同学，你这个理解对了一半。"
    );
    assert_eq!(first("＠1 ", "12 个空先分组。"), "＠1 12 个空先分组。");
    // No prefix, no change; an essay that opens the reply is never touched.
    assert_eq!(first("", "＠学生甲 没有正文。"), "＠学生甲 没有正文。");
    assert_eq!(
        freeze_messages(&[(true, "学生甲，\nDear Amy".into())], "＠学生甲 ", 500).unwrap(),
        ["＠学生甲 学生甲，\nDear Amy"]
    );
    // Only the first message is cleaned.
    assert_eq!(
        freeze_messages(
            &[(false, "先看题。\n＠学生甲 再看选项。".into())],
            "＠学生甲 ",
            500
        )
        .unwrap(),
        ["＠学生甲 先看题。", "＠学生甲 再看选项。"]
    );
}

#[test]
fn fs_delivery_017_address_boundaries() {
    for (prefix, body) in [
        ("＠１２ ", "１２，１３ 两题一起看。"),
        ("＠A ", "@A，@B 分别指文中的两人。"),
        ("＠学生甲 ", "学生甲同学会是这个故事的背景。"),
        ("＠学生甲 ", "@学生甲同学长，先看这里。"),
        ("＠甲组 ", "甲组、乙组分别举了一个例子。"),
        ("＠甲组 ", "＠甲组、＠乙组分别举了一个例子。"),
        ("＠学生甲 ", "学生甲，……"),
        ("重点 ", "重点 在末句。"),
    ] {
        assert_eq!(
            freeze_messages(&[(false, body.to_owned())], prefix, 500).unwrap(),
            [format!("{prefix}{body}")],
            "{body}"
        );
    }
}

#[test]
fn legacy_paragraphs_and_frozen_messages_use_distinct_limits() {
    assert_eq!(
        segments("😀一二三四。后一段！）结束。", 4),
        ["😀一二三四。", "后一段！）结束。"]
    );
    assert_eq!(
        freeze_messages(&[(false, "😀一二三四。".into())], "", 4).unwrap(),
        ["😀一二三", "四。"]
    );
    let row = json!({"answer":"已编辑的题。", "answer_messages":"[\"已冻结的消息。\"]"});
    assert_eq!(answer_messages(&row, 1).unwrap(), json!(["已冻结的消息。"]));
    assert!(freeze_messages(&[], "", 0).is_err());
}

#[test]
fn summary_markers_and_verified_retake_scope_are_preserved() {
    assert_eq!(
        split_summary("正文。\n第12题B，第15题选D。"),
        ("正文。", "第12题B，第15题选D。")
    );
    assert_eq!(
        split_summary("正文【汇总】嵌入【汇总】最后"),
        ("正文【汇总】嵌入", "最后")
    );
    assert_eq!(
        split_unclear("前\n【看不清】9，9\n【看不清】9、٣\n后"),
        (
            "前\n\n\n后".to_owned(),
            vec!["9".to_owned(), "9".into(), "٣".into()]
        )
    );
    assert_eq!(
        without_retake_requests("先看态度，麻烦再拍一张，选项一起带上。下一句。"),
        "先看态度。下一句。"
    );
    assert_eq!(
        without_retake_requests("【范文开始】再拍一张。【范文结束】"),
        "【范文开始】再拍一张。【范文结束】"
    );
}

#[test]
fn fs_delivery_008_printed_and_handwritten_boundary_is_not_recited_to_the_student() {
    let recital = "答题纸上第一段印刷引句到 the meeting 为止，手写从 He took a deep breath 起；第二段印刷引句到 at the gate 为止，手写从 Tom waved at me 起。";
    let text = format!(
        "同学，接下来讲这篇续写。\n\n先说做得好的地方。{recital}题面两段首句都接住了。\n\n{recital}\n\n第一段语言上，have 要改。"
    );
    let cleaned = humanize_writing(&text);
    assert_eq!(
        cleaned,
        "同学，接下来讲这篇续写。\n\n先说做得好的地方。题面两段首句都接住了。\n\n\n\n第一段语言上，have 要改。"
    );
    assert_eq!(
        segments(&cleaned, 500),
        [
            "同学，接下来讲这篇续写。",
            "先说做得好的地方。题面两段首句都接住了。",
            "第一段语言上，have 要改。"
        ]
    );
    assert_eq!(
        humanize_writing(
            "印刷部分到 the meeting 结束，你的手写从 He took a deep breath 开始。印刷引句到 at the gate 为止，手写从 Tom waved 起笔。好。",
        ),
        "好。"
    );
    for kept in [
        "第二段印刷首句到 at the gate 为止，你手写从 Tom waved 起，先交代他已到会更顺。",
        "开头很好，印刷引句到 the meeting 为止，手写从 He took a deep breath 起。",
        "这处手写字母挤在一起，我不算拼写错误。",
        "印刷题面不是你写的，从你手写的第一句起评。",
    ] {
        assert_eq!(humanize_writing(kept), kept);
    }
}

#[test]
fn fs_delivery_009_boundary_cleanup_preserves_questions_criticism_and_non_writing_answers() {
    for kept in [
        "注意不要误把印刷引句读到 the gate 为止，手写从 Tom waved 起。",
        "印刷首句到 the gate 为止，手写应该从 Tom waved 起。",
        "印刷首句到 the gate 为止，手写从 Tom waved 这个错误的过去式起。",
        "印刷首句到 the gate 为止，手写从 Tom waved 起？",
        "请看这个例子：“之前说过。印刷首句到 the gate 为止，手写从 Tom waved 起。”这只是格式示例。",
        "请看这段示例：“之前说过。印刷首句到 the gate 为止，手写从 Tom waved 起。之后再谈衔接。”",
    ] {
        assert_eq!(humanize_writing(kept), kept);
    }
    let boundary = "印刷首句到 the gate 为止，手写从 Tom waved 起。";
    assert_eq!(humanize(boundary, None), boundary);
    assert_eq!(humanize_writing(boundary), "");
}

#[test]
fn human_sentence_fallback_preserves_original_english_and_numbers() {
    let text = "图片4的OCR里有cat和12。后面没问题。";
    assert_eq!(
        humanize(text, None),
        "第4张图的OCR里有cat和12。后面没问题。"
    );
    assert_eq!(
        humanize(text, Some(&mut |_| Some("第4张图有cat和12。".into()))),
        "第4张图有cat和12。后面没问题。"
    );
    assert_eq!(
        humanize(text, Some(&mut |_| Some("第4张图有cat。".into()))),
        humanize(text, None)
    );
}
