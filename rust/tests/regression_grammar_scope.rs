use answer_autopilot::answer_flow::grammar_review::{explanation_guidance, repair_explanation};

#[test]
fn grammar_scope_preserves_the_distinction_between_purpose_and_voice() {
    let old = "第8空填 To collect。收集种子是进温室的目的。to do 表主动，动作在谓语之后；doing 表主动，动作与谓语同时。\n\n第9空填 the。";
    let repaired = repair_explanation("语法填空", old).unwrap();
    assert!(repaired.contains("to do 和 doing 都可以表示主动"));
    assert!(repaired.contains("目的不定式回答“为什么做”"));
    assert!(repaired.contains("也可交代伴随、原因或结果"));
    assert!(repaired.starts_with("第8空填 To collect。收集种子是进温室的目的。"));
    assert!(repaired.ends_with("\n\n第9空填 the。"));
    assert!(repair_explanation("语法填空", &repaired).is_none());

    let doubled = "句首的不定式和句末的不定式是同一层的两个目的，前后都用 to do 才成立。";
    let revised = repair_explanation("语法填空", doubled).unwrap();
    assert!(revised.contains("看它具体解释哪个动作"));
    assert!(explanation_guidance("语法填空").contains("分别判断它们在本句的功能"));
}

#[test]
fn grammar_scope_keeps_the_object_tied_to_the_governing_word() {
    let old = "用 This is the route along which they walked 还原。\n\n从句的宾语就是动词后面的那个位置。介词后面只能接名词、代词、动名词这类名词性成分，接不了主谓齐全的句子。介词提前时，指物只能用 which，指人只能用 whom。";
    let repaired = repair_explanation("其他英语问题", old).unwrap();
    assert!(repaired.starts_with("用 This is the route along which they walked 还原。\n\n"));
    assert!(repaired.contains("由动词直接支配"));
    assert!(repaired.contains("about 后可接 what 从句"));
    assert!(repaired.contains("介词还可以留在句末"));
    assert!(repaired.contains("介词直接放在单独的关系代词前"));
    assert!(explanation_guidance("其他英语问题").contains("由哪个动词或介词支配"));
}

#[test]
fn grammar_scope_distinguishes_the_perfect_auxiliary_from_passive_be() {
    let old = "第12空填 have been restored。主语 the exhibits 是复数，be 用 have，合起来是 have been restored。";
    let repaired = repair_explanation("语法填空", old).unwrap();
    assert!(repaired.contains("完成时的助动词用 have"));
    assert!(repaired.contains("be 用过去分词 been"));
    assert_eq!(repaired.matches("have been restored").count(), 2);
    assert!(repair_explanation("语法填空", &repaired).is_none());
    assert!(explanation_guidance("语法填空").contains("have/has 随主语选择"));
}

#[test]
fn fs_verify_015_nonfinite_voice_is_not_absent() {
    let old = "第8空填 looking。主句已有谓语，此处没有语态可选，只有分词形式要选。";
    let revised = repair_explanation("语法填空", old).unwrap();
    assert!(revised.contains("非谓语同样有主动和被动之分"));
    assert!(revised.contains("逻辑主语"));
    assert!(revised.starts_with("第8空填 looking。"));
    assert!(repair_explanation("语法填空", &revised).is_none());
    assert!(repair_explanation("语法填空", "不能说此处没有语态可选，只有分词形式要选。").is_none());
    assert!(explanation_guidance("语法填空").contains("非谓语动词同样有主动、被动形式"));
}

#[test]
fn grammar_scope_preserves_scoped_reasoning_and_corrections_of_a_bad_rule() {
    let good = [
        "本句的 now 把两个动作放在同一时间，因此这里用现在分词作伴随状语。",
        "这里 without 后面接名词短语 any warning，整体说明开门时的情况。",
        "不能说不定式一定发生在主句谓语之后。要把两个动作放回这个句子里看。",
        "这并非表示 doing 一定与主句谓语同时。时间取决于上下文。",
        "“现在分词总是与谓语同时发生”这句话不准确。",
        "不定式一定发生在主句谓语之后，这种说法过于绝对。",
        "介词直接放在关系代词前时，这里的 with which 是一个短语；也可以把 with 留在从句末尾。",
        "主语是复数，用 have。被动语态需要 be，完成时里 be 用过去分词 been。",
        "主语是复数，be 用 are，合起来是 are painted。",
    ];
    for draft in good {
        assert!(repair_explanation("语法填空", draft).is_none(), "{draft}");
    }
    assert!(repair_explanation("应用文", "现在分词总是和谓语同时发生。").is_none());
    assert_eq!(explanation_guidance("应用文"), "");
}
