use super::*;
mod spread;
use std::collections::{BTreeMap,HashSet};
use crate::cursor::fingerprint::sequence_ratio;
pub(super) const WORD:&str=r"[A-Za-z]+(?:[-'’][A-Za-z]+)*";
const LABEL:&str=r"(?<![A-Za-z])([A-D])\s*[.．、]\s*";
const NUM:&str=r"(?<!\d)(\d{1,3})(?!\d)";
static SHEETS:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../../helpdesk/autopilot/cloze_transcripts.json")).unwrap());
pub(super) fn options(v:&Value)->Value{let value=if let Some(o)=v.as_object(){if o.len()!=4||!"ABCD".chars().all(|l|o.get(&l.to_string()).is_some_and(Value::is_string)){return json!({})}"ABCD".chars().map(|k|format!("{k}. {}",s(v,&k.to_string()))).collect::<Vec<_>>().join("\n")}else{v.as_str().unwrap_or("").to_string()};
 let re=rx(LABEL);let labels=re.captures_iter(&value).flatten().collect::<Vec<_>>();if labels.iter().map(|m|&m[1]).collect::<String>()!="ABCD"||!value[..labels[0].get(0).unwrap().start()].trim().is_empty(){return json!({})}
 let mut opts=json!({});let mut seen=HashSet::new();for(i,l)in labels.iter().enumerate(){let word=value[l.get(0).unwrap().end()..labels.get(i+1).map_or(value.len(),|m|m.get(0).unwrap().start())].trim();let word=rx(r"(?:\s+[×√X]|\s*[\u3400-\u9fff，、]{1,12})\s*\z").replace(word,"");if !yes(&format!(r"^{WORD}(?:\s+{WORD}){{0,7}}\z"),&word)||word.split_whitespace().skip(1).any(|w|matches!(w,"X"|"A"|"B"|"C"|"D")){return json!({})}let word=word.split_whitespace().collect::<Vec<_>>().join(" ");if !seen.insert(word.to_lowercase()){return json!({})}opts[&l[1]]=json!(word);}
 opts
}
/// Distinguish the subject before a change from its resulting state. Include
/// only a later verbatim cue from this passage, never an answer or annotation.
pub(crate) fn change_focus(item:&Value)->Option<String>{
    if item["options"].as_object()?.len()!=4{return None}
    let stem=s(item,"stem");
    let (left,right)=stem.split_once("____")?;
    let passage=s(item,"passage");
    let (_,rest)=passage.split_once(stem)?;
    let cue=sentences(rest).into_iter().find(|line|
        yes(r"(?i)\b(previous|former|original|previously|as before|once again|back to|return(?:ed|ing|s)?|restor(?:e|ed|ing)|regain(?:ed|ing|s)?)\b",line)
        && line.chars().count()<=280 && words(WORD,line).len()>=4)?;
    if yes(r"(?i)\b(became|becomes?|turned|grew|got)\s*$",left){
        return Some(format!("空格在变化动词之后，要找变化的结果。结合后文核对时间顺序：{}",cue.trim()));
    }
    if !yes(r"(?i)\b(a|an|the|its|their|my|her|his|your|our)\s*$",left){return None}
    let re=rx(r"(?i)^\s*([a-z-]+(?:\s+[a-z-]+)?)\s+(became|becomes?|turned|grew|got)\s+([a-z-]+)");
    let m=re.captures(right).ok()??;
    Some(format!("空格修饰主语 {}，要判断变化前的特征。{} {} 描述变化后。请从后文还原原来的状态，再逐项比较：{}",&m[1],&m[2],&m[3],cue.trim()))
}
pub(crate) fn cloze_option_line(before:&str,after:&str)->bool{
    let row=format!("{before} {after}");
    rx(LABEL).find_iter(&row).flatten().take(2).count()==2
}
fn checked(sheet:&Value,wanted:&BTreeSet<String>)->Value{let mut out=json!({});let sentences=list(&sheet["sentences"]).iter().filter_map(Value::as_str).collect::<Vec<_>>();for n in wanted{let tag=format!("[{n}]");let rows=sentences.iter().enumerate().filter(|(_,s)|s.contains(&tag)).collect::<Vec<_>>();let opts=options(&sheet["options"][n]);if rows.len()!=1||!truthy(&opts){continue}let(i,s)=rows[0];if s.matches(&tag).count()==1{let mask=|s:&str|rx(r"\[\d+\]").replace_all(&s.replace(&tag,"____"),"…").into_owned();let span=sentences[i.saturating_sub(5)..sentences.len().min(i+4)].join(" ");out[n]=json!({"passage":mask(&span),"stem":mask(s),"options":opts});}}out}
fn page(text:&str)->(Vec<(String,Value)>,Vec<String>){let row=rx(r#"^\s*(?:[().（） '"’AXBCD×✔√]{1,6})?\s*(\d{1,3})\s*[.．、)）]?\s*(?=A\s*[.．、])"#);let labels=rx(LABEL);let raw=text.lines().chain([""]).collect::<Vec<_>>();let(mut opts,mut blocks,mut lines)=(vec![],vec![],vec![]);let mut table=false;
 for(i,line)in raw.iter().enumerate(){if yes(r"(?i)参考答案|答案解析|答案汇总|【答案】|^\s*答案\s*[:：]|\b(?:answer key|correct answers?)\b",line){if !lines.is_empty(){blocks.push(lines.join(" "));}break}
 if let Some(r)=row.captures(line).ok().flatten(){table=true;let mut text=line[r.get(0).unwrap().end()..].to_string();let letters=|s:&str|labels.captures_iter(s).flatten().map(|m|m[1].to_string()).collect::<String>();if letters(&text)=="AB"{let next=raw.get(i+1).unwrap_or(&"").trim_start();if yes(r"^C\s*[.．、]",next)&&letters(next)=="CD"{text.push(' ');text.push_str(next)}}let bank=options(&json!(text));if truthy(&bank){opts.push((r[1].to_string(),bank))}}
 let actual=rx(r"[（(][\u3400-\u9fff]{1,12}[)）]").replace_all(line,"");if actual.contains("完形填空"){table=false;lines.clear()}
 if table||labels.is_match(&actual).unwrap_or(false)||actual.trim().is_empty()||yes(r"[\u3400-\u9fff]",&actual){if !lines.is_empty(){blocks.push(lines.join(" "));lines.clear();}}else{lines.push(actual.trim().to_owned());}
 }(opts,blocks)
}
fn mixed(block:&str,wanted:&BTreeSet<String>)->bool{let nums:Vec<i32>=wanted.iter().filter_map(|n|n.parse().ok()).collect();let Some((lo,hi))=nums.iter().min().zip(nums.iter().max())else{return false};let usual=rx(r"(?i)^(?:[,.:]\d|-year|s\b|st\b|nd\b|rd\b|th\b|\s+(?:countries|years|months|people|hours)\b)");let re=rx(NUM);let marks=re.captures_iter(block).flatten().filter_map(|m|{let n=m[1].parse::<i32>().ok()?;(n>=lo-14&&n<=hi+14&&!usual.is_match(&block[m.get(0).unwrap().end()..]).unwrap_or(false)).then_some(n)}).collect::<Vec<_>>();marks.iter().collect::<HashSet<_>>().len()>=4&&marks.windows(2).any(|p|p[1]<=p[0])}
fn sentences(s:&str)->Vec<&str>{rx(r"(?<=[.!?])\s+").split(s).flatten().collect()}
fn excerpts(block:&str,wanted:&BTreeSet<String>)->Vec<(String,(String,String))>{let re=rx(NUM);let marks=re.captures_iter(block).flatten().collect::<Vec<_>>();let mut out=vec![];
 for(i,m)in marks.iter().enumerate(){let n=&m[1];if !wanted.contains(n){continue}let at=m.get(0).unwrap();let adjacent=[i.checked_sub(1),i.checked_add(1).filter(|j|*j<marks.len())].into_iter().flatten().any(|j|{let other=&marks[j];let dist=if at.start()<other.get(0).unwrap().start(){block[at.start()..other.get(0).unwrap().start()].chars().count()}else{block[other.get(0).unwrap().start()..at.start()].chars().count()};other[1].parse::<i32>().unwrap_or(0)-n.parse::<i32>().unwrap_or(0)==j as i32-i as i32&&(9..500).contains(&dist)});if !adjacent{continue}
 let (left,right)=(sentences(&block[..at.start()]),sentences(&block[at.end()..]));let (l,r)=(left.last().unwrap().trim_end_matches([' ','_']),right[0].trim_start_matches([' ','_']));let stem=format!("{l} ____ {r}").trim().to_string();if words(WORD,&stem).len()<6||stem.chars().count()>440{continue}let passage=left.iter().rev().nth(1).copied().into_iter().chain([stem.as_str()]).chain(right.get(1).copied()).collect::<Vec<_>>().join(" ").trim().to_string();if words(WORD,&passage).len()<14||passage.chars().count()>1100||yes(r"[a-z]\s+(?:[A-Z][a-z]+ing|However|When|While|These|Those|The|Our|We|They)\s",&passage)||format!("{l}{r}").contains("__"){continue}out.push((n.into(),(stem,passage)));}
 out
}
fn context(rows:&[(String,String)])->Option<&(String,String)>{let chosen=rows.last()?;let edges=|stem:&str|{let(l,r)=stem.split_once("____")?;let mut a=words(WORD,l);a.drain(..a.len().saturating_sub(5));let mut b=words(WORD,r);b.truncate(5);Some([a,b])};let first=edges(&chosen.0)?;for other in &rows[..rows.len()-1]{let second=edges(&other.0)?;for side in 0..2{let(a,b)=(&first[side],&second[side]);if a.is_empty()!=b.is_empty(){return None}let c=a.len().min(b.len());let(a,b)=if side==0{(&a[a.len()-c..],&b[b.len()-c..])}else{(&a[..c],&b[..c])};if ["not","no","never","without"].iter().any(|w|a.iter().any(|x|x==w)!=b.iter().any(|x|x==w))||sequence_ratio(&a.concat(),&b.concat(),true)<0.84{return None}}}Some(chosen)}
pub fn cloze_items(q:&Value,t:&Value,nums:&BTreeSet<String>,search_candidates:bool)->Result<Value>{let selected=set(&t["images"]);let mut wanted=nums.iter().filter(|n|!n.is_empty()&&n.chars().all(|c|c.is_ascii_digit())).cloned().collect::<BTreeSet<_>>();let mut verified=json!({});if s(t,"type")!="完形填空"||selected.is_empty()||wanted.is_empty(){return Ok(verified)}
 let photos=list(&q["image_catalog"]).iter().filter(|p|p["image_number"].as_i64().is_some_and(|i|selected.contains(&i))).collect::<Vec<_>>();if let Some(v)=spread::separate(q,t,&photos,&wanted,search_candidates)?{return Ok(v)}
 if selected.len()==1&&photos.len()==1&&let Some(d)=fingerprint(photos[0])&&let Some(sheet)=list(&SHEETS).iter().find(|s|s["photo"]==d){verified=checked(sheet,&wanted);wanted.retain(|n|verified.get(n).is_none());if wanted.is_empty(){return Ok(verified)}}
 let mut banks=BTreeMap::<String,Vec<Value>>::new();let mut contexts=BTreeMap::<String,Vec<(String,String)>>::new();for image in &selected{let mut t=t.clone();t["images"]=json!([image]);let mut seen=HashSet::new();let pages=task_pages(q,&t).into_iter().filter(|p|seen.insert(p.clone())).map(|p|page(&p)).collect::<Vec<_>>();let interleaved=pages.iter().flat_map(|(_,b)|b).any(|b|mixed(b,&wanted));for(rows,blocks)in pages{for(n,opts)in rows{if wanted.contains(&n){banks.entry(n).or_default().push(opts)}}if !interleaved{for bl in blocks{for(n,v)in excerpts(&bl,&wanted){contexts.entry(n).or_default().push(v);}}}}}
 let mut located=BTreeMap::<String,Vec<(String,String)>>::new();let all=list(&q["image_catalog"]);for rec in list(&q["grading"]["images"]){if s(rec,"status")!="GRADED"{continue}let img=all.iter().find(|p|!p["id"].is_null()&&p["id"]==rec["message_id"]).and_then(|p|p["image_number"].as_i64()).or_else(||(rec["message_id"].is_null()||all.iter().all(|p|p["id"].is_null())).then(||rec["image"].as_i64()).flatten());if !img.is_some_and(|i|selected.contains(&i)){continue}let mats=list(&rec["materials"]).iter().filter(|m|s(m,"type")=="完形填空").collect::<Vec<_>>();if mats.len()!=1{continue}for i in list(&mats[0]["items"]){let n=string_number(&i["number"]);if !wanted.contains(&n)||!truthy(&i["located"])||s(i,"before").is_empty()||s(i,"after").is_empty(){continue}let bank=options(&i["options"]);if truthy(&bank){banks.entry(n.clone()).or_default().push(bank);if cloze_option_line(s(i,"before"),s(i,"after")){continue}let stem=format!("{} ____ {}",s(i,"before"),s(i,"after"));located.entry(n).or_default().push((stem.clone(),stem))}}}
 spread::supplement(q,&photos,&wanted,&mut banks,&mut contexts);
 let mut result=json!({});for n in &wanted{let v=&t["items"][n];let opt=options(&v["options"]);let has=truthy(&opt);let rows=banks.entry(n.clone()).or_default();if has{rows.push(opt)}let Some(last)=rows.last()else{continue};if !rows.iter().all(|b|b.as_object().unwrap().iter().all(|(k,v)|v.as_str().unwrap().to_lowercase()==s(last,k).to_lowercase())){continue}
 let stem=s(v,"stem");let mut candidates=located.remove(n).unwrap_or_default();if has&&stem.matches("____").count()==1&&words(WORD,stem).len()>=12{candidates.push((stem.into(),stem.into()));}
 candidates.extend(contexts.remove(n).unwrap_or_default());if let Some((stem,passage))=context(&candidates)&&words(WORD,passage).len()>=10{result[n]=json!({"passage":passage,"stem":stem,"options":last});}}
 if search_candidates{let missing=wanted.iter().filter(|n|result.get(*n).is_none()).cloned().collect();for(n,i)in super::cloze_grid::matched_candidates(q,t,&missing)?.as_object().into_iter().flat_map(|o|o.iter()){if banks.get(n).into_iter().flatten().all(|b|b==&i["options"]){result[n]=i.clone();}}}
 result.as_object_mut().unwrap().extend(verified.as_object().unwrap().clone());Ok(result)
}
pub fn paired_options(photos:&[&Value],wanted:&BTreeSet<String>)->Result<Value>{super::cloze_grid::paired_options(photos,wanted)}

