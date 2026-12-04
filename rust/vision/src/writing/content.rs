use super::{column_sections, page_hint, salutation_conflict, spaced_json};
use crate::{
    checked_papers::{rows, text, truthy},
    detector::PageOcr,
    photo_url,
    photos::PhotoResult,
};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{collections::HashSet, path::Path, sync::LazyLock};
pub(super) static GENRES: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        (
            "书信 / 邮件",
            r"邮件|回信|书信|封.{0,4}信|\be-?mail\b|\bletter\b",
        ),
        (
            "投稿 / 征文短文",
            r"投稿|征文|征稿|稿件|专栏|写一篇.{0,10}(?:短文|文章)",
        ),
        ("发言稿 / 演讲稿", "发言稿|演讲|致辞"),
        ("通知 / 海报 / 倡议书 / 启事", "通知|海报|倡议书|告示|启事"),
        ("日记", "日记"),
    ]
    .into_iter()
    .map(|(n, s)| (n, Regex::new(&format!("(?i){s}")).unwrap()))
    .collect()
});
static LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^。\n]*(?:请|假定你是|假如你是|假设你是)[^。\n]*").unwrap());
static END: LazyLock<Regex> = LazyLock::new(|| Regex::new("第二节|续写").unwrap());
static FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^（学生发来的文件《(.+?)》的全文）").unwrap());
static JOIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\n\s*").unwrap());
static ARCHAEOLOGIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\barch(?:ae|e)ologists?\b").unwrap());
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("题头|标题|段首|段落开头|印刷开头|两段开头").unwrap());
static BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new("原文|源文|要求|故事背景").unwrap());
fn cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}
fn chinese_lines(raw: &str) -> String {
    JOIN.replace_all(raw, |m: &regex::Captures| {
        let range = m.get(0).unwrap();
        if raw[..range.start()].chars().next_back().is_some_and(cjk)
            && raw[range.end()..].chars().next().is_some_and(cjk)
        {
            String::new()
        } else {
            range.as_str().to_owned()
        }
    })
    .into_owned()
}
pub fn writing_section(raw: &str) -> &str {
    let start = raw
        .find("写作")
        .and_then(|n| raw[n..].find("第一节").map(|i| n + i))
        .unwrap_or(0);
    let body = &raw[start..];
    let offset = body
        .char_indices()
        .nth(3)
        .map(|(n, _)| n)
        .unwrap_or(body.len());
    END.find(&body[offset..])
        .map_or(body, |m| &body[..offset + m.start()])
}
fn fact(raw: &str, image: Value) -> Option<Value> {
    let mut lines = Vec::new();
    let mut genres = HashSet::new();
    for m in LINE.find_iter(writing_section(raw)) {
        let found: Vec<_> = GENRES
            .iter()
            .filter(|(_, r)| r.is_match(m.as_str()))
            .map(|(name, _)| *name)
            .collect();
        if !found.is_empty() {
            genres.extend(found);
            lines.push(m.as_str().trim())
        }
    }
    if genres.len() != 1 {
        return None;
    }
    let sentence = lines[..lines.len().min(2)]
        .join("；")
        .chars()
        .take(200)
        .collect::<String>();
    Some(json!({"genre":genres.into_iter().next()?,"sentence":sentence,"image":image}))
}
pub fn prompt_task(
    ocr: &mut PageOcr,
    question: &Value,
    task: &Value,
    references: &[Value],
) -> Option<Value> {
    if task["type"] != "应用文" {
        return None;
    }
    let mut numbers: Vec<_> = rows(&task["unit"]["prompt"])
        .iter()
        .filter_map(|e| e.get(0))
        .filter_map(|n| n.as_i64().or_else(|| text(n).parse().ok()))
        .map(Value::from)
        .collect();
    if numbers.is_empty() {
        numbers = rows(&task["images"]).to_vec()
    }
    for reference in references
        .iter()
        .filter(|r| numbers.contains(&r["image"]) && truthy(&r["text"]))
    {
        if let Some(f) = fact(text(&reference["text"]), reference["image"].clone()) {
            return Some(f);
        }
    }
    for n in numbers {
        let Some(page) = rows(&question["image_catalog"])
            .iter()
            .find(|p| p["image_number"] == n)
        else {
            continue;
        };
        let result = column_sections(ocr, page).unwrap_or_else(|e| {
            eprintln!("作文题面分栏复读失败，沿用原图：{e}");
            None
        });
        let app = result.map(|v| chinese_lines(&v[0])).unwrap_or_default();
        let source = if app.is_empty() {
            text(&page["text"])
        } else {
            &app
        };
        if let Some(f) = fact(source, n) {
            return Some(f);
        }
    }
    for p in rows(&question["parts"]) {
        if let Some(named) = FILE.captures(text(&p["text"]))
            && let Some(mut f) = fact(text(&p["text"]), Value::Null)
        {
            f["source"] = format!("学生发来的文件《{}》", &named[1]).into();
            return Some(f);
        }
    }
    None
}
pub fn genre_note(fact: Option<&Value>, wrong: &str) -> String {
    let Some(f) = fact else { return String::new() };
    let place = if truthy(&f["image"]) {
        format!("图{} 印刷文字识别，可能有错字", f["image"])
    } else if truthy(&f["source"]) {
        text(&f["source"]).into()
    } else {
        "学生发来的文字".into()
    };
    let genre = text(&f["genre"]);
    let mut out = format!(
        "\n\n【题面里的写作任务（{place}）】{}\n这篇要求的文体是「{genre}」：审文体、评分和范文都按这个文体，不要换成别的文体。",
        text(&f["sentence"])
    );
    if !wrong.is_empty() {
        out += &format!(
            "\n【文体核对】上一次讲解把文体说成了「{wrong}」，和题面不符。这次按「{genre}」重讲。"
        )
    }
    out
}
pub fn guidance(kind: &str, has_draft: bool, draft: &str) -> String {
    let mut note = String::new();
    if has_draft {
        note += "区分拼写错误、英语的规范拼写变体和表达偏好；建议另一种写法时说明原因。原卷有阅卷分数时先看原图，写清卷面分和你按课程给的估分。卷面没写扣分原因，就只讲能从正文核实的问题。";
        if ARCHAEOLOGIST.is_match(draft) {
            note +=
                "原稿涉及的 archeologist 和 archaeologist 都是有效拼写，不能把两者的差异列为错拼。"
        }
    }
    if kind == "读后续写" {
        note += if has_draft {
            "对照原文和两段首句，分别查明叙述者身份、各人物行动、已发生的事、最后的提议或待解决问题。引用对应原文和学生原句核对人物与先后次序，范文一并改正已证实的偏差。缺原文时只处理可核实的语言，不强加新的冲突，也不判断主线或完整分数。"
        } else {
            "依据已有原文和两段首句核对叙述者、人物行动、事件顺序和待解决的问题。围绕学生所问解释如何发展情节。原文有缺口时，说明哪些建议需结合原文核对。"
        }
    }
    if kind == "作文其他" && !has_draft {
        note += "学生未提供具体习作时，根据其自述给出可执行的练习和自查方法。把可能的错误原因写成可自行核查的例子，不据此诊断学生，更不保证单种练习能消除所有语法错误。"
    }
    note
}

/// Compose the student's turn from the exact slices assigned to this essay in the plan.
pub fn writing_turn(ocr:&mut PageOcr, question:&Value, task:&Value, material_study_request:bool, words:&str)->String{
    let mut sources=std::collections::HashMap::new();
    for page in rows(&question["history"]).iter().flat_map(|h|rows(&h["parts"]))
        .chain(rows(&question["parts"])).chain(rows(&question["image_catalog"])){
        if let Some(id)=page["id"].as_i64(){sources.insert(id,page);}
    }
    // The caller names the sender; a bare nickname line here read as something the student said.
    let mut lines=Vec::new();
    let mut drafts=Vec::new();let kind=text(&task["type"]);
    for binding in rows(&task["writing_sources"]){
        let Some(src)=binding["id"].as_i64().and_then(|i|sources.get(&i))else{continue};
        let raw=text(&src["text"]);
        let a=binding["span"][0].as_u64().unwrap_or(0) as usize;
        let b=binding["span"][1].as_u64().unwrap_or(0) as usize;
        let mut excerpt=raw.chars().skip(a).take(b.saturating_sub(a)).collect::<String>();
        let label=match text(&binding["role"]){
            "prompt"=>{
                let columns=column_sections(ocr,src).unwrap_or_else(|error|{eprintln!("作文题面分栏复读失败，沿用原图：{error}");None});
                let section=columns.as_ref().and_then(|cols|match kind{"应用文"=>Some(&cols[0]),"读后续写"=>Some(&cols[1]),_=>None}).filter(|s|!s.is_empty());
                if let Some(section)=section{excerpt=section.clone()}else if super::interleaved(raw){excerpt=format!("本页两栏识别成了同一行，分节片段可能夹入别题或缺原文。仅据能辨明的部分作答。\n{excerpt}")}
                "本题写作要求和题面"
            },
            "draft"=>{
                if kind=="读后续写"&&let Ok(Some(draft))=super::continuation_draft(ocr,src){
                    excerpt=draft;
                }
                drafts.push(excerpt.clone());"学生习作"
            },
            "request"=>"本次提问",
            "material"=>"本任务待辨认材料",
            _=>continue
        };
        lines.push(format!("【{label}】\n{}",if excerpt.is_empty(){"（未识别出文字）"}else{&excerpt}));
    }
    if material_study_request{
        lines.push("学生问怎样从这些素材中选取、积累表达。用这几页中可辨认的例句，示范如何选一句、换个场景用出来并检查。页边练习只在学生点名询问时讲。".into());
    }else{
        lines.push("批改前分清题面要求与学生习作；印刷题面、开头提示及参考文字不能当作学生写的。待辨认材料仅按原文证据归属。仍缺题面时明确说明能核对的范围，不虚构题目或据此评判切题程度。".into());
        let mut advice=guidance(kind,!drafts.is_empty(),&drafts.join("\n"));
        if kind=="作文其他" && drafts.is_empty() && !["应用文","续写","书信","写信","邮件","投稿","通知","演讲稿","发言稿","倡议书","读后感"].iter().any(|s|words.contains(s)){
            advice+="学生未指定体裁，先给各类作文都能练的步骤。应用文和续写有不同要求，用到各自方法时说明适用体裁。";
        }
        if !advice.is_empty(){lines.push(advice)}
    }
    lines.join("\n\n")
}
pub fn unit_instructions(task: &Value, index: usize, total: usize) -> String {
    format!(
        "学生本次提问：{}\n本次共 {total} 部分，现在只写第 {index} 部分。{}完整范文用独立两行【范文开始】、【范文结束】包住全文；最后单列【汇总】。",
        text(&task["focus"]),
        if index == 1 {
            "开头称呼同学。"
        } else {
            "开头点明接下来讲哪一篇。"
        }
    )
}
fn unit_rule(kind: &str, has_draft: bool) -> &'static str {
    if has_draft {
        "只评以下单元，图号、位置和首尾词限定范围，勿评同页其他习作。照抄原错；批注不是学生原文。读不清的原词写 [?]。答题纸上先按字形逐段区分印刷引句和手写正文，一行内也可能换笔；这是批改前的核对，讲解里不交代印刷到哪里、手写从哪里起，像老师当面批改一样直接讲学生写的内容。清点的首尾词只用来找位置。给定的标题、引句、续写两段首句照原图保留；从每段手写起笔处评改。首句和故事原文分开核对，不当成学生习作，讲解只引用说明问题所需的原句；缺完整要求时只评有依据的内容，不估总分。"
    } else if kind == "读后续写" {
        "只有题面。只处理指定单元，图号、位置和首尾词限定范围，勿串入同页其他题面。根据原文和两段首句，直接回答学生本次具体的构思问题，逐项说明理由。例子只写能说明所问的情节或句子。学生明确要求完整范文时再写全文。"
    } else {
        "只有题面。只处理指定单元，图号、位置和首尾词限定范围，勿串入同页其他题面。根据已有写作要求和学生具体所问提供指导，不把印刷题面当作学生习作；只讲有依据的内容。学生明确要求完整范文时再写全文。"
    }
}
pub fn unit_content(
    ocr: &mut PageOcr,
    question: &Value,
    task: &Value,
    instructions: &str,
    side: u32,
    references: &[Value],
) -> PhotoResult<Value> {
    let unit = &task["unit"];
    let images = rows(&task["images"]);
    let photos = rows(&question["image_catalog"]);
    let kind = text(&task["type"]);
    let mut units = rows(&question["context_plan"]["writing_units"])
        .iter()
        .filter(|u| rows(&u["draft"]).iter().any(|r| images.contains(&r[0])))
        .cloned()
        .collect::<Vec<_>>();
    if units.is_empty() {
        units.push(unit.clone())
    }
    let conflict = !salutation_conflict(&units, photos).is_empty();
    let fields: &[&str] = if conflict {
        &["prompt", "draft"]
    } else {
        &["label", "prompt", "draft", "first", "last"]
    };
    let obj: Map<_, _> = fields
        .iter()
        .map(|k| (k.to_string(), unit[k].clone()))
        .collect();
    let mut bounds = spaced_json(&obj.into());
    if conflict {
        bounds += "\n本页旧清点与照片中的称呼有冲突。请按指定区域、实际文体和原文重新辨认并批改。"
    }
    if truthy(&task["salutation_fix"]) {
        bounds += "\n【原题称呼核对】";
        bounds += text(&task["salutation_fix"])
    }
    let draft = rows(&unit["draft"]);
    let rule = unit_rule(kind, !draft.is_empty());
    let photo = |n: &Value| photos.iter().find(|p| &p["image_number"] == n);
    let draft_text = draft
        .iter()
        .filter_map(|r| photo(&r[0]))
        .map(|p| text(&p["text"]))
        .collect::<Vec<_>>()
        .join("\n");
    let mut note = guidance(kind, !draft.is_empty(), &draft_text);
    if truthy(&unit["planning_notes"]) {
        note += &format!(
            "\n题面上的{}是本篇构思笔记。以习作区域的最终正文为准逐段批改，只给这篇一份反馈。",
            rows(&unit["planning_notes"])
                .iter()
                .map(text)
                .collect::<Vec<_>>()
                .join("、")
        )
    }
    let evidence = &unit["paragraph_evidence"];
    if truthy(evidence) {
        note += &format!(
            "\n本次以图{}的手写全文为一篇续写批改。题面页另附一段短稿，两张原图均随本任务提供。全文第一段开头可定位到“{}”；第二段从“{}”起，后面另有手写正文“{}…”。两段合在一次批改中，逐段对照原图。",
            unit["draft"][0][0],
            text(&evidence["first"]),
            text(&evidence["second"]),
            text(&evidence["after_second"])
        )
    }
    let prev = &unit["paired_from"]["delivered"];
    if truthy(prev) {
        note += &format!(
            "\n本次补齐了上一轮批改所缺的材料。结合学生原话和实际已发段落续答；如先前误称学生没发原文或习作，说明现在已找到并更正。重点解释补看原文后才能判断或需要改正的内容。已讲对的语言问题不重复。\n【上次学生原话】\n{}\n【上次此篇已送达的讲解】\n{}",
            text(&prev["request"]),
            text(&prev["body"])
        );
        if truthy(&prev["teacher"]) {
            note += &format!(
                "\n【老师已人工补充给这位学生】\n{}\n接着老师已说明的内容作答，不再重复承诺或要求补发。",
                text(&prev["teacher"])
            )
        }
    }
    let prompt_pages: HashSet<i64> = rows(&unit["prompt"])
        .iter()
        .filter_map(|r| r[0].as_i64().or_else(|| text(&r[0]).parse().ok()))
        .collect();
    let original_key = |r: &Value| {
        r["image"]
            .as_i64()
            .filter(|n| prompt_pages.contains(n) && truthy(&r["text"]))
    };
    let mut found = Vec::<(i64, &Value)>::new();
    for r in references.iter().rev() {
        if let Some(n) = original_key(r) {
            if let Some(v) = found.iter_mut().find(|x| x.0 == n) {
                v.1 = r
            } else {
                found.push((n, r))
            }
        }
    }
    if !found.is_empty() {
        bounds += "\n\n【作业帮找到的原题题面（印刷原文，只用来核对题目要求和原文；学生习作以照片为准）】\n";
        bounds += &found
            .iter()
            .map(|(n, r)| format!("图{n}：{}", text(&r["text"])))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
    bounds += &genre_note(
        prompt_task(ocr, question, task, references).as_ref(),
        text(&task["genre_fix"]),
    );
    let mut content = vec![json!({"type":"text","text":rule})];
    let hand: HashSet<_> = draft.iter().filter_map(|r| r[0].as_i64()).collect();
    for n in images {
        let p = photo(n).ok_or("作文清点图号没有对应原图")?;
        let number = n.as_i64().ok_or("作文图号不是整数")?;
        let heading = rows(&unit["prompt"])
            .iter()
            .filter(|r| r[0] == *n)
            .all(|r| HEADING.is_match(text(&r[1])) && !BODY.is_match(text(&r[1])));
        let continuation = if kind=="读后续写" && hand.contains(&number) {
            super::continuation_draft(ocr,p).unwrap_or(None)
        } else {
            None
        };
        let hint = if let Some(draft)=continuation {
            format!("\n本页的应用文和续写并排。下面只抄答题卡的续写答题区，两段都在，按这一区域及原图核对本篇。另一栏不参与本篇批改。\n{draft}")
        } else if hand.contains(&number)
            && heading
            && (prompt_pages.is_empty() || prompt_pages.iter().any(|n| !hand.contains(n)))
        {
            "\n习作原图，逐字核实最终保留的手写正文；难辨的字母不列为拼写错误。".into()
        } else {
            page_hint(ocr, p, Some(kind))
        };
        content.push(json!({"type":"text","text":format!("图{number}{hint}")}));
        content.push(photo_url::encode_image(
            ocr,
            Path::new(text(&p["image_path"])),
            side,
        )?);
    }
    if let Some(regions) = task["separate_prompt_regions"].as_object() {
        for (n, regions) in regions {
            let locations = rows(regions)
                .iter()
                .map(|r| format!("{}：{}", text(&r[1]), text(&r[0])))
                .collect::<Vec<_>>()
                .join("；");
            content.push(json!({"type":"text","text":format!("图{n}另有独立题面（{locations}）。这些区域与当前手稿尚未配对，勿据此判偏题、估分或编写范文。")}));
            let number = Value::from(n.parse::<i64>()?);
            if !images.contains(&number) {
                let part = photo(&number)
                    .ok_or("独立题面没有对应原图".into())
                    .and_then(|p| {
                        photo_url::encode_image(ocr, Path::new(text(&p["image_path"])), side)
                    });
                match part {
                    Ok(v) => content.push(v),
                    Err(e) => {
                        eprintln!(
                            "独立作文题面图{n}无法附原图，保留已清点的位置并继续批改手稿：{e}"
                        );
                        content.push(json!({"type":"text","text":"这张独立题面只附了清点记录。"}))
                    }
                }
            }
        }
    }
    if truthy(&task["separate_prompt_regions"]) {
        note += "本篇只评手稿中可见的内容。系统会另外说明独立题面的位置，无需请学生重拍这些题面。"
    }
    let final_text = [instructions, note.as_str(), bounds.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    content.push(json!({"type":"text","text":final_text}));
    Ok(content.into())
}

#[cfg(test)]
mod tests {
    use super::unit_rule;

    #[test]
    fn fs_ticket_014_prompt_only_guidance_respects_writing_kind_and_unit_scope() {
        let continuation = unit_rule("读后续写", false);
        assert!(continuation.contains("两段首句"));
        for kind in ["应用文", "作文其他"] {
            let rule = unit_rule(kind, false);
            assert!(rule.contains("写作要求"));
            assert!(!rule.contains("两段首句"));
            assert!(!rule.contains("情节"));
        }
        for kind in ["读后续写", "应用文", "作文其他"] {
            let rule = unit_rule(kind, false);
            assert!(rule.contains("只处理指定单元"));
            assert!(rule.contains("学生明确要求完整范文时再写全文"));
        }
        assert!(unit_rule("读后续写", true).contains("照抄原错"));
    }

    #[test]
    fn fs_delivery_008_draft_marking_checks_the_printed_boundary_without_reciting_it() {
        for kind in ["读后续写", "应用文"] {
            let rule = unit_rule(kind, true);
            assert!(rule.contains("区分印刷引句和手写正文"));
            assert!(rule.contains("讲解里不交代印刷到哪里、手写从哪里起"));
            assert!(!rule.contains("分别说明"));
        }
    }
}
