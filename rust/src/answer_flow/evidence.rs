//! Locate question numbers, original options and verbatim quotes within the selected photographs.
use super::*;
use crate::{config::truthy,materials::fingerprint};
use serde_json::json;
use std::{sync::LazyLock,collections::HashSet};
mod grammar;
mod grammar_print;
pub use grammar_print::task_grammar_evidence;
pub mod align;
mod reading;
mod insertion;
mod completion;
mod cloze_grid;
mod gap_photo;
mod paper_ocr;
#[cfg(feature = "native-ocr")]
pub(crate) fn original_text(path: &std::path::Path) -> Result<String> {
    paper_ocr::with_engine(|ocr| answer_vision::paper::original_text(ocr, path).map_err(|e| e.to_string()))
}
use paper_ocr::{printed_line_order,reading_blocks};
pub use reading::{runs_on,same_stem,inference_paragraph,matches_visible_options,visual as visual_choices};
pub use completion::{cloze_items,paired_options};
pub(crate) use completion::{cloze_option_line,change_focus};
pub use insertion::{gap_items,matched_sheet as matched_gap_sheet,printed as printed_gap_items,checked_gap_reasoning};
mod grading;
pub use grading::task_grading;
mod papers;
pub use papers::{checked_print_rows,reviewed_ink_for,reviewed_ink_notes,whole_material_name};
pub use grammar::grammar_blank_evidence;
pub(super) fn string_number(v:&Value)->String{if let Some(n)=v.as_i64(){n.to_string()}else{v.as_str().unwrap_or_default().to_string()}}
pub fn material_items(q:&Value,t:&Value,numbers:&BTreeSet<String>)->Result<Value>{
    let mut t=t.clone();let mut selected=set(&t["images"]);
    if truthy(&t["checked_section"]){let section=s(&t,"checked_section");let sheet=&VERIFIED["sections"][section];
        if sheet.is_object()&&t["type"]==sheet["type"]{
            let wanted=crate::intake_text::question_numbers(s(&t,"targets")).map_err(|e|e.to_string())?.into_iter().map(|n|n.to_string()).collect::<BTreeSet<_>>();
            let digests=list(&t["images"]).iter().map(|id|list(&q["image_catalog"]).iter().find(|p|p["image_number"]==*id).and_then(fingerprint)).collect::<Option<BTreeSet<String>>>();
            if digests==Some(list(&sheet["pages"]).iter().filter_map(Value::as_str).map(str::to_owned).collect())&&wanted.iter().all(|n|sheet["items"].get(n).is_some()){
                let mut result=json!({});let passage=list(&VERIFIED["printed"][section]).iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
                for n in wanted.intersection(numbers){let item=&sheet["items"][n];if truthy(&item["options"]){
                    let opts="ABCD".chars().zip(list(&item["options"])).map(|(l,v)|(l.to_string(),v.clone())).collect::<serde_json::Map<_,_>>();
                    result[n]=json!({"passage":passage,"stem":item["stem"],"options":opts});
                }else{result[n]=json!({"passage":item["stem"],"stem":format!("第{n}空"),"options":VERIFIED["gap_bank"]});}}if truthy(&result){return Ok(result)}
            }
        }
    }
    let kind=crate::planning::quoted::review_kind(&t).to_string();if !matches!(kind.as_str(),"阅读理解"|"七选五"|"完形填空"){return Ok(json!({}))}
    t["type"]=json!(kind);
    if selected.is_empty(){
        let own=list(&q["parts"]).iter().filter(|p|s(p,"kind")=="image"&&s(p,"role")!="context").map(|p|&p["id"]).collect::<Vec<_>>();
        let images=list(&q["image_catalog"]).iter().filter(|p|own.contains(&&p["id"])).map(|p|p["image_number"].clone()).collect::<Vec<_>>();
        if images.is_empty(){return Ok(json!({}))}t["images"]=json!(images);selected=set(&t["images"]);
    }
    let photos=list(&q["image_catalog"]).iter().filter(|p|p["image_number"].as_i64().is_some_and(|n|selected.contains(&n))).collect::<Vec<_>>();
    let mut photographed=json!({});
    if matches!(kind.as_str(),"阅读理解"|"完形填空")&&photos.iter().filter(|p|truthy(&p["image_path"])).filter_map(|p|p["image_number"].as_i64()).collect::<BTreeSet<_>>()==selected{
        for(n,item)in checked_print_rows(&photos,&kind,numbers,"").as_object().into_iter().flat_map(|o|o.iter()){
            let passage=if truthy(&item["excerpt"]){s(item,"excerpt").to_string()}else{item["paragraphs"].as_object().into_iter().flat_map(|o|o.values()).filter_map(Value::as_str).collect::<Vec<_>>().join("\n")};
            if !passage.is_empty()&&(truthy(&item["reviewed_choice"])||truthy(&item["location_explanation"])){
                photographed[n]=json!({"passage":passage,"stem":item["stem"],"options":item["options"]});}
        }
    }
    let remaining=numbers.iter().filter(|n|photographed.get(*n).is_none()).cloned().collect::<BTreeSet<_>>();if remaining.is_empty()&&truthy(&photographed){return Ok(photographed)}
    let mut rows=match kind.as_str(){"阅读理解"=>{let mut rows=reading::reading_items(q,&t,&remaining,&photos)?;for row in rows.as_object_mut().unwrap().values_mut(){let event=super::repairs::event_evidence(s(row,"passage"),s(row,"stem"));if !event.is_empty(){row["passage"]=json!(event)}}rows},"七选五"=>return gap_items(q,&t,numbers),_=>cloze_items(q,&t,&remaining,true)?};
    rows.as_object_mut().unwrap().extend(photographed.as_object().unwrap().clone());Ok(rows)
}
pub static VERIFIED:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../helpdesk/autopilot/verified_papers.json")).unwrap());
pub static READINGS:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../helpdesk/autopilot/reading_transcripts.json")).unwrap());
pub fn reading_transcript<'a>(photos:&[&Value],numbers:&BTreeSet<String>,include_rows:bool)->Option<&'a Value>{
    if photos.is_empty(){return None}let digests:Option<BTreeSet<_>>=photos.iter().map(|p|fingerprint(p)).collect();let digests=digests?;let mut rows=None;
    for sheet in list(&READINGS){let matched:BTreeSet<_>=list(&sheet["photos"]).iter().filter_map(Value::as_str).map(str::to_owned).collect();if matched!=digests{continue}
        if truthy(&sheet["question_rows_only"]){if include_rows&&numbers.iter().any(|n|sheet["questions"].get(n).is_some()){rows=Some(sheet);}}
        else if !truthy(&sheet["requires_question_scope"])||!numbers.is_empty()&&numbers.iter().all(|n|sheet["questions"].get(n).is_some()){return Some(sheet)}
    }rows
}
pub fn supporting_quote(item:&Value,quote:&str)->String{
    if !(4..=48).contains(&QUOTE_TOKEN.find_iter(quote).filter(|m|m.as_str().as_bytes()[0].is_ascii_alphabetic()).count()){return String::new()}
    printed_quote(s(item,"passage"),quote)
}
// Keep original byte offsets so the student sees the printed punctuation and line breaks.
static QUOTE_TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
    let word = r"[A-Za-z]+(?:-[ \t]*\r?\n[ \t]*[A-Za-z]+)*";
    regex::Regex::new(&format!("{word}(?:['‘’]{word})?|[0-9]+")).unwrap()
});
pub(super) fn printed_quote(passage:&str,quote:&str)->String{
    static WORD: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[A-Za-z]+(?:['‘’][A-Za-z]+)?|[0-9]+").unwrap());
    let norm=|s:&str|s.to_ascii_lowercase().replace(['‘','’'],"'").replace(['-',' ','\t','\r','\n'],"");
    let plain=rx(r"\[\d+\]").replace_all(quote,"");
    let locate = |tokens: &regex::Regex| {
        let wanted: Vec<_> = tokens.find_iter(&plain).map(|m| norm(m.as_str())).collect();
        if wanted.is_empty() { return None; }
        let ms: Vec<_> = tokens.find_iter(passage).collect();
        let words: Vec<_> = ms.iter().map(|m| norm(m.as_str())).collect();
        words.windows(wanted.len()).enumerate().find_map(|(i, row)| {
            let literal = &passage[ms[i].start()..ms[i + row.len() - 1].end()];
            (row == wanted && !literal.contains("[…]")).then_some(literal)
        })
    };
    // Preserve matching of ordinary hyphenated compounds even at a line ending.
    locate(&WORD).or_else(|| {
        if (passage.contains('-') && passage.contains('\n')) || (quote.contains('-') && quote.contains('\n')) {
            locate(&QUOTE_TOKEN)
        } else { None }
    }).unwrap_or_default().to_owned()
}
pub fn source_text(items:&Value)->String{
    let mut grouped:Vec<(String,Vec<String>)>=vec![];
    for n in number_keys(items){let i=&items[&n];let opts=i["options"].as_object().into_iter().flat_map(|o|o.iter()).map(|(k,v)|format!("{k}. {}",v.as_str().unwrap_or(""))).collect::<Vec<_>>().join(" | ");
        let bank=i["options"].as_object().is_some_and(|o|o.len()==7&&"ABCDEFG".chars().all(|c|o.contains_key(&c.to_string())));let passage=s(i,"passage");let stem=s(i,"stem");
        let (key,mut entry)=if bank&&passage.contains("____"){(format!("本卷共用选项 {opts}"),format!("{stem}\n{passage}"))}else{(passage.into(),format!("第{n}题 {stem}\n{opts}"))};
        if let Some(focus)=change_focus(i){entry.push_str(&format!("\n定位提示：{focus}"))}
        if let Some((_,v))=grouped.iter_mut().find(|(k,_)|k==&key){v.push(entry)}else{grouped.push((key,vec![entry]))}
    }
    let mut result=vec![];let mut budget=14000i64;
    for(shared,questions)in grouped{let mut remaining=budget-shared.chars().count() as i64-if result.is_empty(){0}else{2};let mut lines=vec![shared];
        for q in questions{let n=q.chars().count() as i64+1;if n<=remaining{remaining-=n;lines.push(q)}}
        if lines.len()>1{budget=remaining;result.push(lines.join("\n"))}
    }result.join("\n\n")
}
pub fn task_pages(q:&Value,t:&Value)->Vec<String>{
    let nums=set(&t["images"]);let cleaned=list(&q["cleaned_images"]);let mut out=vec![];
    for p in list(&q["image_catalog"]){if p["image_number"].as_i64().is_some_and(|n|nums.contains(&n)){
        for text in [s(p,"text"),cleaned.iter().rev().find(|c|c["image"]==p["image_number"]).map_or("",|c|s(c,"text"))]{if !text.is_empty(){out.push(text.into())}}
    }}out
}
pub fn printed_rows(pages:&[String])->Vec<Value>{
    let number=rx(r"(?m)^\s*(?:\((\d{1,3})\)|（(\d{1,3})）|(\d{1,3})[.、．)])\s*");
    let opt=rx(r"(?<!\S)([A-G])[.、．:：)]\s*");let mut out=vec![];
    for text in pages{let starts:Vec<_>=number.captures_iter(text).flatten().collect();for(i,m)in starts.iter().enumerate(){let block=text[m.get(0).unwrap().end()..starts.get(i+1).map_or(text.len(),|x|x.get(0).unwrap().start())].trim();
        let labels:Vec<_>=opt.captures_iter(block).flatten().collect();let order:Vec<_>=labels.iter().map(|x|x[1].to_owned()).collect();if !matches!(order.concat().as_str(),"ABCD"|"ABCDEFG"){continue}
        let mut options=json!({});for(k,l) in labels.iter().enumerate(){options[&l[1]]=json!(block[l.get(0).unwrap().end()..labels.get(k+1).map_or(block.len(),|x|x.get(0).unwrap().start())].trim());}
        if options.as_object().unwrap().values().any(|v|!truthy(v)){continue}
        let n=(1..4).find_map(|i|m.get(i)).unwrap().as_str();out.push(json!({"number":n,"source_ordinal":i+1,"stem":block[..labels[0].get(0).unwrap().start()].trim(),"options":options,"option_order":order}));
    }}out
}
pub fn missing_targets(targets:&str,summary:&str)->Vec<String>{
    let re=rx(r"^\s*(?:(巩固|拓展|基础|提高)(?:练习)?)?第?\s*(\d{1,3})(?:\s*[-~～—–至]\s*(\d{1,3}))?\s*[空题]?\s*\z");let mut needed=BTreeSet::new();
    for s in targets.split([',','，','、','；',';']){let Some(c)=re.captures(s).ok().flatten() else{return vec![]};let a=c[2].parse::<u32>().unwrap_or(0);let b=c.get(3).and_then(|v|v.as_str().parse().ok()).unwrap_or(a);
        if a==0||a>b||b>=a+100{return vec![]}let section=c.get(1).map_or("",|m|m.as_str());for n in a..=b{needed.insert((section.to_string(),n));}
    }
    let found:HashSet<_>=crate::segments::summary_items(summary,true,false,false).unwrap_or_default().into_iter().filter(|(_,l,w)|!(w.is_empty()&&l.is_empty())).map(|(n,_,_)|n).collect();
    needed.into_iter().map(|(s,n)|format!("{s}{n}")).filter(|n|!found.contains(n)).collect()
}

