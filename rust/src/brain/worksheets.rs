//! Per-article and per-blank evidence that enters the first answer request.
use super::*;
use crate::{answer_flow::{self,evidence as e},config::truthy,materials::fingerprint};
use answer_vision::{detector::PageOcr,printed_choices,reading_print};
use std::collections::HashSet;
pub(super) fn pairs(v:&Value)->impl Iterator<Item=(&String,&Value)>{v.as_object().into_iter().flatten()}
fn bank(v:&Value,limit:usize)->String{pairs(v).map(|(k,v)|format!("{k}. {}",front(s(v),limit))).collect::<Vec<_>>().join(" | ")}
fn ordered(v:&Value,letters:&str,separator:&str)->String{letters.chars().map(|c|format!("{c}. {}",s(&v[c.to_string()]))).collect::<Vec<_>>().join(separator)}
pub(super) fn add(current:&mut String,heading:&str,text:&str,tail:&str){if !text.is_empty(){current.push_str(heading);current.push_str(text);current.push_str(tail);}}
pub(super) fn gap(ocr:&mut PageOcr,current:&mut String,q:&Value,t:&Value,selected:&[&Value],want:&BTreeSet<String>)->Result<(),String>{
    let witness=items(&t["_gap_witness"]).iter().map(s).collect::<Vec<_>>().join("\n");add(current,"\n\n【原图同号旁与本机看图吻合的印刷片段】\n",&witness,"\n每条只对应标明的那一侧，结合原图另一侧比较选项。");
    let pages=e::task_pages(q,t);let mut options=crate::planning::gap::choice_evidence(&pages.iter().map(String::as_str).collect::<Vec<_>>())?;
    let sheet=e::matched_gap_sheet(selected);let reviewed=sheet.and_then(|s|e::printed_gap_items(s,want));
    if let Some(reviewed)=reviewed.filter(truthy){
        let first=pairs(&reviewed).next().unwrap().1;options=ordered(&first["options"],"ABCDEFG","\n");
        let lines=pairs(&reviewed).map(|(_,i)|format!("{}：{}",s(&i["stem"]),s(&i["passage"]))).collect::<Vec<_>>().join("\n");
        add(current,"\n\n【逐空核对的原图上下文】\n",&lines,"\n比较两个都能承接空前的候选时，保留空后句中的并列动作和条件。具体指出干扰项接上了哪里，再说最终选项怎样接住整段。");
    }else{
        let mut pairs=vec![];
        for l in selected{
            let Some(r)=l["image_number"].as_i64().and_then(|n|items(&q["image_catalog"]).iter().rev().find(|p|p["image_number"]==n+1))else{continue};
            if l["question_id"].is_null()||l["question_id"]!=r["question_id"]||!selected.iter().any(|x|x["id"]==r["id"]){continue}
            if let Some(o)=printed_choices::split_gap_options(s(&l["text"]),s(&r["text"])){pairs.push((*l,o));}
        }
        if let [(left,choices)]=pairs.as_slice(){
            options=choices.iter().map(|(c,v)|format!("{c}. {v}")).collect::<Vec<_>>().join("\n");
            let passage=answer_vision::gap_passage::split_gap_passage(ocr,left,&choices[&'A']);
            add(current,"\n\n【七选五正文，从题型标题到选项区局部重读】\n",&passage,"");
        }
    }
    add(current,"\n\n【学生试卷选项 OCR，原图优先】\n",&options,"\n按空前后文选句，汇总对应这里的字母和选项开头。");Ok(())
}
fn cloze_notes(q:&Value,t:&Value,photos:&[&Value])->Vec<String>{
    let mut result=vec![answer_flow::cloze::verified_notes(q,t)];
    let raw=s(&t["targets"]);let nums=crate::intake_text::question_numbers(raw).unwrap_or_default();let table=&answer_flow::RULES;
    let omara=&table["cloze_explanation"];let matched=photos.len()==1&&fingerprint(photos[0]).as_deref()==omara["OMARA_PHOTO"].as_str();
    if matched{
        static ALL:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^(?:全部|全篇|整篇|所有)(?:题目?|空)?\z").unwrap());
        let mut rows=pairs(&omara["_PRINTED_NOTES"]).filter_map(|(n,v)|{let n=n.parse::<u32>().ok()?;(nums.contains(&n)||nums.is_empty()&&ALL.is_match(raw.trim())).then(||(n,format!("第{n}空：{}",s(v))))}).collect::<Vec<_>>();rows.sort_by_key(|p|p.0);result.push(rows.into_iter().map(|(_,v)|v).collect::<Vec<_>>().join("\n"));
    }
    let loc=&table["cloze_locations"];let hashes=photos.iter().map(|p|fingerprint(p)).collect::<Option<BTreeSet<_>>>();
    if (2..=3).contains(&photos.len())&&hashes.is_some_and(|v|v.contains(s(&loc["SQUIER_PASSAGE"]))&&v.iter().any(|h|items(&loc["SQUIER_OPTIONS"]).iter().any(|v|v==h))&&v.iter().all(|h|h==s(&loc["SQUIER_PASSAGE"])||items(&loc["SQUIER_OPTIONS"]).iter().any(|v|v==h))){
        let wanted=[43,46,49].into_iter().filter(|n|raw.contains("全部")||nums.contains(n)).collect::<Vec<_>>();
        if !wanted.is_empty(){let sentences=items(&loc["SQUIER"]);let mut lines=vec![];
            for(i,v)in sentences.iter().enumerate(){let x=s(v);if wanted.iter().any(|n|x.contains(&format!("[{n}]"))){lines.push(x.to_owned());if x.contains("[49]")&&let Some(next)=sentences.get(i+1){lines.push(format!("下一句：{}",s(next)));}}}
            result.push(format!("【本卷印刷句界，方括号内为原空号】\n{}",lines.join("\n")));
        }
    }
    result
}
static CLOZE:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../helpdesk/autopilot/cloze_transcripts.json")).unwrap());
pub(super) fn printed(ocr:&mut PageOcr,current:&mut String,q:&Value,t:&mut Value,photos:&[&Value],kind:&str,wanted:&BTreeSet<String>,sheet:&Value)->Result<(Value,Value),String>{
    let whole=e::whole_material_name(t);
    let reviewed=e::checked_print_rows(photos,kind,wanted,whole);let printed=&sheet["questions"];let mut verified=json!({});
    if kind=="完形填空"{
        if photos.len()==1{let ink=crate::planning::classifier::ink_notes(&[photos[0].clone()],&CLOZE,&wanted.iter().filter_map(|n|n.parse().ok()).collect());add(current,"\n",&ink,"");}
        for note in cloze_notes(q,t,photos){add(current,"\n\n",&note,"");}
        let mut options=answer_flow::cloze::photographed_options(q,t,wanted);
        let missing=wanted.iter().filter(|n|options.get(*n).is_none()).cloned().collect::<BTreeSet<_>>();
        if !missing.is_empty(){let paired=e::paired_options(photos,&missing)?;for(n,v)in pairs(&paired){options[n]=v.clone();}}
        let rows=pairs(&options).map(|(n,v)|format!("第{n}空 {}",bank(v,usize::MAX))).collect::<Vec<_>>().join("\n");add(current,"\n本卷印刷选项：\n",&rows,"");
    }
    for(n,row)in pairs(&reviewed){
        let mut line=format!("第{n}题 {}\n{}",s(&row["stem"]),ordered(&row["options"],"ABCD"," | "));
        add(&mut line,"\n同篇印刷原句：",s(&row["excerpt"]),"");
        for (i,v)in pairs(&row["paragraphs"]){line.push_str(&format!("\n原图第{i}段：{}",s(v)));}
        if truthy(&row["reviewed_choice"]) && q["intent"]["category"] != 6 {
            line.push_str(&format!("\n本卷按题干和上下文复核：{}",s(&row["explanation"])));
        }
        if s(&t["focus"]).contains("定位")||s(&t["focus"]).contains("题文同序"){add(&mut line,"\n题干的分歧首次出现的位置与后文印证：",s(&row["location_explanation"]),"");}
        verified[n]=line.into();
    }
    if kind=="完形填空"{
        let remaining=wanted.iter().filter(|n|verified.get(*n).is_none()).cloned().collect();let local=e::cloze_items(q,t,&remaining,false)?;
        let mut rows=pairs(&local).collect::<Vec<_>>();rows.sort_by_key(|(n,_)|n.parse::<u32>().unwrap_or(u32::MAX));
        let text=rows.into_iter().map(|(n,v)|format!("第{n}空 {}\n{}",s(&v["stem"]),bank(&v["options"],usize::MAX))).collect::<Vec<_>>().join("\n");
        add(current,"\n本卷按空号对应的原句与选项：\n",&text,"");current.push_str("\n先将选项放回对应空号，核对句法和搭配，再通读同篇全文。需要时用前文、后文或跨页段落中的人物变化、因果、转折和复现解释为什么选。遇到状态发生变化或恢复的描写，要区分变化前、变化后和恢复时的状态，核对空格修饰的是哪一步，再用原文排除最易混的另一项。按本卷各题的印刷位置对应空号和选项。");
    }
    if kind=="阅读理解"{
        if let [p]=photos{
            let missing=wanted.iter().filter(|n|verified.get(*n).is_none()&&printed.get(*n).is_none()).cloned().collect();let options=reading_print::anchored_options(p,items(&q["image_catalog"]),&q["grading"],&missing);
            for(n,v)in pairs(&options){let source=if truthy(&v["repeat_photo"]){format!("（被遮选项按同卷图片{}的印刷字母补齐）",v["repeat_photo"])}else{String::new()};
                verified[n]=format!("第{n}题 {}{source}\n{}",s(&v["stem"]),ordered(&v["options"],"ABCD"," | ")).into();}
        }
        for(n,v)in pairs(printed){if !wanted.contains(n)||verified.get(n).is_some()||!truthy(&v["stem"]){continue}
            let mut choices=e::visual_choices(v);if !truthy(&choices){choices=v["visible_options"].clone();}if !truthy(&choices){continue}
            let stem=s(&v["stem"]);let mut line=format!("第{n}题 {stem}\n{}",ordered(&choices,"ABCD"," | "));
            add(&mut line,"\n核对本题原句与选项的措辞：",s(&v["evidence_note"]),"");
            if let Some((num,para))=e::inference_paragraph(&sheet["paragraphs"],stem){line.push_str(&format!("\n本题限定第{num}段，按这段作答：{para}"));}
            let event=answer_flow::repairs::event_evidence(&items(&sheet["paragraphs"]).iter().map(s).collect::<Vec<_>>().join("\n"),stem);
            add(&mut line,"\n题干指定事件与所问动作出现在这句原文：",&event,"");verified[n]=line.into();
        }
    }
    let mut seen=HashSet::new();let mut lines=vec![];
    for row in e::printed_rows(&e::task_pages(q,t)){let n=s(&row["number"]);if wanted.contains(n)&&verified.get(n).is_none(){
        let line=format!("第{n}题 {}\n{}",front(s(&row["stem"]),350),bank(&row["options"],240));if seen.insert(line.clone()){lines.push(line)}
    }}
    add(current,"\n\n【由本次照片按题号分开的印刷题干和选项】\n",front(&lines.join("\n"),8000),"\n同号时用练习标题和题干定位。逐项从本题读取字母及原文，解释排除项也照本题原文。");
    if truthy(&verified){add(current,"\n\n【对应原图已逐项校对的印刷题干和选项】\n",&pairs(&verified).map(|(_,v)|s(v)).collect::<Vec<_>>().join("\n"),"\n本题引用选项时沿用以上印刷原文与字母。");
        if s(&t["focus"]).contains("答案")||s(&t["focus"]).contains("老师说"){current.push_str("\n学生转述的参考答案或老师意见按各自来源表述，遇到分歧用本卷原句和各项措辞核对。");}
        if pairs(&verified).any(|(n,_)|truthy(&printed[n]["visible_options"])){current.push_str("\n[…] 表示纸面拍到的选项在这里少了词，不从相邻栏补写。结合题干指定段落与各项看得见的两侧词句，足以区分时照常讲结论；引用只用看得见的原词。");}
    }
    if kind=="阅读理解"{
        if t.get("_reading_context").is_none(){let mut reading=t.clone();reading["type"]=kind.into();t["_reading_context"]=super::paper::reading_context(ocr,q,&reading).into();}
        add(current,"\n\n",s(&t["_reading_context"]),"");current.push('\n');current.push_str(s(&super::SCOPE["READING_SCOPE"]));
        let genre=sheet["reading_genre"].as_str().filter(|s|!s.is_empty()).unwrap_or(s(&t["reading_genre"]));add(current,"\n本篇文体线索：",genre,"。按这篇正文核实。");
        if !wanted.is_empty() && printed.as_object().is_some_and(|rows|
            rows.len()==wanted.len() && wanted.iter().all(|n|rows.contains_key(n))) {
            let focus = s(&t["focus"]).replace(' ', "");
            for rule in items(&sheet["overview_claim_edits"]) {
                if rule["comparison_label"].as_str().is_some_and(|label|!label.is_empty() && focus.contains(label)) {
                    add(current,"\n这组原图上可用于跨篇比较的印刷依据：",s(&rule["source"]),"");
                }
            }
        }
        current.push_str("\n学生比较不同篇的得分时，先结合当前这篇说明考点。涉及另一篇的文体和内容，要有那一篇自己的正文依据；归因个人失分还要核对相应作答。共同点题要在每个对象的原句里分别核实选项说的完整动作、对象及条件。遇到 may、might、could、potential，解释原句和选项时保留它们在句中表达的可能性与范围。讲清竞争项后，在给学生的正文里点明最后选哪项及其依据。");
        current.push_str("\n判断作者目的、举例或引用的作用时，核对题干指向谁、哪个动作，以及它支持的具体观点。引用所在句及相邻句；其他人物或其他段落的事实不能替代这个证据。");
    }Ok((reviewed,verified))
}
