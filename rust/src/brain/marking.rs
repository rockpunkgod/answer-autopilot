//! Connect each U2 marking observation to the words next to its printed question number.
use super::*;
use crate::{config::{spelling,truthy},planning::is_objective};
use fancy_regex::Regex as Fancy;
use std::collections::HashMap;

fn letters(s:&str)->String{s.to_lowercase().chars().filter(char::is_ascii_lowercase).collect()}
fn printed(words:&str,page:&str)->bool{
    let key=letters(words);if key.len()<8{return false}
    // Any consecutive match of this length satisfies the original longest-substring test.
    let need=(key.len()*7).div_ceil(10);(0..=key.len()-need).any(|i|page.contains(&key[i..i+need]))
}
fn anchored(number:&str,before:&str,after:&str,raw:&str)->Option<bool>{
    static NOISE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^[\s.．,_]{0,4}\d{2}").unwrap());
    let pat=Fancy::new(&format!(r"(?<!\d){}(?!\d)",regex::escape(number))).ok()?;
    let before=letters(before);let after=letters(after);let start=tail(&before,8);let end=front(&after,8);let mut found=None;
    for m in pat.find_iter(raw).flatten(){if NOISE.is_match(front(&raw[m.end()..],7)){continue}
        let left=letters(tail(&raw[..m.start()],80));let right=letters(front(&raw[m.end()..],120));
        if start.len()>=5&&tail(&left,18).contains(start)||end.len()>=5&&front(&right,45).contains(end){return Some(true)}
        found=Some(false);
    }found
}
fn image_number<'a>(q:&'a Value,r:&'a Value)->&'a Value{
    items(&q["image_catalog"]).iter().rev().find(|p|p["id"]==r["message_id"]).map_or(&r["image"],|p|&p["image_number"])
}
pub fn blank_map(q:&Value,t:&Value,kind:&str)->String{
    let target=t["targets"].as_str().unwrap_or_default().split(['（','(']).next().unwrap_or_default();
    let wanted=crate::intake_text::question_numbers(target).unwrap_or_default();
    let mut texts=HashMap::new();
    for p in items(&q["image_catalog"]){texts.insert(p["image_number"].as_i64(),vec![s(&p["text"])]);}
    for p in items(&q["cleaned_images"]){texts.entry(p["image"].as_i64()).or_default().push(s(&p["text"]));}
    let mut lines=vec![];
    for r in items(&q["grading"]["images"]){
        let image=image_number(q,r);let selected=items(&t["images"]);if !selected.is_empty()&&!selected.contains(image)||r["status"]!="GRADED"{continue}
        let raws=texts.get(&image.as_i64()).map_or(&[][..],Vec::as_slice);let page=letters(&raws.join(" "));
        for m in items(&r["materials"]){
            if truthy(&m["type"])&&m["type"]!=kind{continue}
            let mut entries=vec![];
            for i in items(&m["items"]){
                let n=spelling(&i["number"]);let before=s(&i["before"]);let after=s(&i["after"]);let hint=s(&i["hint"]);
                let requested=n.parse::<u32>().is_ok_and(|number|wanted.contains(&number));
                // Some readers split an option row into "before" and "after".
                // The printed-row reader checks its labels. It is never a sentence.
                if kind=="完形填空" && crate::answer_flow::evidence::cloze_option_line(before,after){continue}
                let extended=(kind=="完形填空"&&requested).then(||raws.first().and_then(|page|super::cloze_context::continuation(&n,before,after,page))).flatten();
                let corrected_options=truthy(&i["options"])&&i["mark"]=="错";
                if corrected_options{
                    entries.push(format!("{n} 本行选项：{}",spelling(&i["options"])));
                }
                if let Some(context)=extended{
                    entries.push(format!("{n} 原图印刷空号：…{before} ____\n同篇空后补读（原图 OCR）：\n{context}"));
                    continue;
                }
                if corrected_options&&truthy(&i["located"])&&!before.is_empty()&&!after.is_empty(){
                    entries.push(format!("{n} 原图印刷空号：…{before} ____ {after}…"));
                    continue;
                }
                if before.is_empty()&&after.is_empty()&&hint.is_empty(){continue}
                // Geometry-confirmed rows are rendered by task_grammar_evidence. The original
                // marking pass may have dropped an article or the hint on this very row.
                if kind=="语法填空"&&requested&&i["print_anchor"].is_object(){continue}
                let anchors=raws.iter().filter_map(|r|anchored(&n,before,after,r)).collect::<Vec<_>>();
                if !anchors.is_empty()&&!anchors.contains(&true){continue}
                let flag=if printed(before,&page)||printed(after,&page){""}else{"（这几个词没在识别文字里找到，仅供参考）"};
                if m["type"]=="阅读理解"{entries.push(format!("{n}：…{before} … {after}…{flag}"))}else{
                    let clue=if hint.is_empty(){String::new()}else{format!(" ({hint})")};entries.push(format!("{n}：…{before} ____{clue} {after}…{flag}"));
                }
            }
            if !entries.is_empty(){let name=m["material"].as_str().filter(|s|!s.is_empty()).unwrap_or("未命名材料");lines.push(format!("图片{}《{name}》\n{}",spelling(image),entries.join("\n")));}
        }
    }lines.join("\n")
}
pub fn wrong_numbers(q:&Value,t:&Value,kind:&str,targets:Option<&BTreeSet<String>>)->String{
    let images=items(&t["images"]);let mut out=vec![];
    for r in items(&q["grading"]["images"]){let image=image_number(q,r);
        if !images.is_empty()&&!images.contains(image)||r["status"]!="GRADED"{continue}
        for m in items(&r["materials"]){
            let typ=s(&m["type"]);if is_objective(kind)&&is_objective(typ)&&typ!=kind{continue}
            let mut numbers=if m["verified_wrong"].is_null(){
                items(&m["items"]).iter().filter(|i|i["mark"]=="错").map(|i|spelling(&i["number"])).collect()
            }else{items(&m["verified_wrong"]).iter().map(spelling).collect::<Vec<_>>()};
            if let Some(wanted)=targets{numbers.retain(|n|wanted.contains(n));}
            if !numbers.is_empty(){let name=m["material"].as_str().filter(|s|!s.is_empty()).unwrap_or("未命名材料");
                out.push(format!("图片{}《{name}》（{}）：{}",spelling(image),if typ.is_empty(){"题型未知"}else{typ},numbers.join("、")));}
        }
    }out.join("\n")
}
pub fn thumbnail_gap(q:&Value,t:&Value)->bool{
    if t["type"]!="完形填空"||truthy(&t["items"])||truthy(&t["recovered"]){return false}
    let sel=items(&t["images"]);let photos=if sel.is_empty(){items(&q["parts"]).iter().filter(|p|p["kind"]=="image").collect::<Vec<_>>()}else{items(&q["image_catalog"]).iter().filter(|p|sel.contains(&p["image_number"])).collect()};
    if photos.is_empty()||photos.iter().any(|p|truthy(&p["image_path"]))||crate::answer_flow::keys::task_references(q,t).iter().any(|r|sel.is_empty()||sel.contains(&r["image"])){return false}
    static PHRASE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"\b[A-Za-z]+(?:[ ,]+[A-Za-z]+){4}\b").unwrap());
    !photos.into_iter().chain(items(&q["cleaned_images"]).iter().filter(|p|sel.is_empty()||sel.contains(&p["image"]))).chain(items(&q["parts"]).iter().filter(|p|p["kind"]=="text")).any(|p|PHRASE.is_match(s(&p["text"])))
}
pub(super) fn page_questions(q: &Value, task: &Value, wanted: &std::collections::BTreeSet<String>) -> String {
    let pages = items(&task["images"]);
    let mut notes = Vec::new();
    for page in items(&q["grading"]["images"]).iter().filter(|p| pages.contains(&p["image"])) {
        for note in items(&page["page_questions"]) {
            let n = s(&note["number"]);
            if note["message_id"] == page["message_id"] && note["type"] == task["type"]
                && wanted.contains(n) && !s(&note["text"]).is_empty()
            {
                let line = format!("第{n}题：{}", s(&note["text"]));
                if !notes.contains(&line) { notes.push(line); }
            }
        }
    }
    notes.join("\n")
}
