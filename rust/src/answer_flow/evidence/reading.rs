use super::*;
use std::collections::{HashMap,HashSet};
fn english(t:&str)->Vec<String>{words(r"[A-Za-z]+(?:['’][A-Za-z]+)?",t).into_iter().map(|w|w.replace('’',"'")).collect()}
pub fn same_stem(a:&str,b:&str)->bool{let(x,y)=(english(a),english(b));x.len()>=4&&x.len()==y.len()&&words(r"\d+",a)==words(r"\d+",b)&&x.iter().zip(y.iter()).all(|(a,b)|a==b||a.len().min(b.len())>=5&&crate::cursor::fingerprint::sequence_ratio(a,b,true)>=0.90)}
fn as_bank(v:&Value)->bool{v.as_object().is_some_and(|o|o.len()==4&&"ABCD".chars().all(|c|o.get(&c.to_string()).and_then(Value::as_str).is_some_and(|t|!english(t).is_empty())))}
pub fn visual(row:&Value)->Value{let v=&row["options"];if as_bank(v){return v.clone()}let text=v.as_str().unwrap_or("");let re=rx(r"(?<![A-Za-z])([A-G])\s*[.．、]\s*");let labels:Vec<_>=re.captures_iter(text).flatten().collect();if labels.iter().map(|m|&m[1]).collect::<String>()!="ABCD"||!text[..labels[0].get(0).unwrap().start()].trim().is_empty(){return json!({})}
 let mut bank=json!({});for(i,c)in labels.iter().enumerate(){bank[&c[1]]=json!(text[c.get(0).unwrap().end()..labels.get(i+1).map_or(text.len(),|m|m.get(0).unwrap().start())].trim());}if as_bank(&bank){bank}else{json!({})}}
pub fn matches_visible_options(bank:&Value,fragments:&Value)->bool{let Some(o)=fragments.as_object()else{return false};if o.is_empty()||o.len()!=bank.as_object().map_or(0,|b|b.len()){return false}o.iter().all(|(k,v)|{let Some(raw)=v.as_str()else{return false};let Some(full)=bank[k].as_str()else{return false};if raw.contains("[…]")&&english(raw).len()<3{return false}let pat=raw.split("[…]").map(|p|english(p).iter().map(|w|format!("{} ",regex::escape(w))).collect::<String>()).collect::<Vec<_>>().join("(?:[^ ]+ )*");yes(&format!(r"^{pat}\z"),&format!("{} ",english(full).join(" ")))})}
pub fn inference_paragraph(paras:&Value,stem:&str)->Option<(usize,String)>{let re=rx(r"(?i)^What can (?:we (?:learn|infer)|be inferred)\b[^?]{0,110}?\b(?:in|from) paragraph ([1-9][0-9]?)\s*\?\z");let m=re.captures(stem.trim()).ok()??;if words(r"(?i)\bparagraphs?\b",stem).len()!=1{return None}let i=m[1].parse::<usize>().ok()?;let p=list(paras).get(i-1)?.as_str()?;(!p.contains("[…]")).then(||(i,p.to_string()))}
const NUMBER:&str=r"(?m)(?:^\s*(?:第\s*)?|(?<=\s)(?=\d{1,3}[.．]\s*(?:Wh|How|According|Which)))(\d{1,3})\s*[.．、)]\s*";
const HEADING:&str=r"(?m)^\s*[A-D]\s*$";
/// What a page leaves open: the passage under its last heading, no question after it.
struct Open {
    /// The number of the question before that heading, and whether the one before it fits.
    last: Option<i64>,
    certain: bool,
    passage: String,
}
fn left_open(text: &str) -> Option<Open> {
    let numbers = rx(NUMBER).captures_iter(text).flatten().collect::<Vec<_>>();
    let number = |back: usize| numbers.iter().rev().nth(back).and_then(|m| m[1].parse::<i64>().ok());
    let last = number(0);
    let certain = last.is_some() && number(1) == last.map(|n| n - 1);
    let rest = numbers.last().map_or(text, |m| &text[m.get(0).unwrap().end()..]);
    let heading = rx(HEADING).find_iter(rest).flatten().last()?;
    let mut lines: Vec<&str> = rest[heading.end()..].trim().lines().collect();
    // The line at the foot of the page: "高二英语 第3页（共17页）".
    while lines.last().is_some_and(|line| english(line).is_empty()) {
        lines.pop();
    }
    let passage = lines.join("\n");
    // Under a letter the student wrote beside the last question stand its options, not a passage.
    if yes(r"(?m)^\s*[A-D]\s*[.．、]", &passage) || english(&passage).len() < 8 {
        return None;
    }
    Some(Open { last, certain, passage })
}
/// Does the text at the top of a page, before question `first`, go on with that passage? Its
/// questions are the next ones in the paper. Where a number was misread, or every passage counts
/// from 1, the sentence cut in two tells; but not against numbers that say otherwise: pages sent
/// in reverse, the same page again, or a page left out between them, which skips the three or
/// more questions of a passage. One or two numbers are easily lost (ticket 914: 27, then 29).
fn goes_on(open: &Open, first: i64, top: &str) -> bool {
    open.last == Some(first - 1)
        || (first == 1 || open.last.is_none_or(|last| first > last && (!open.certain || first <= last + 3)))
            && !yes(r#"[.!?]["'”’)]*\s*$"#, &open.passage)
            && top.trim_start().starts_with(|c: char| c.is_ascii_lowercase())
}
/// Do the first questions of a page belong to a passage that starts on the page before?
pub fn runs_on(before: &str, page: &str) -> bool {
    let Some(first) = rx(NUMBER).captures(page).ok().flatten() else { return false };
    let top = &page[..first.get(0).unwrap().start()];
    !yes(HEADING, top)
        && (english(top).len() < 25
            || left_open(before).is_some_and(|open| first[1].parse().is_ok_and(|n| goes_on(&open, n, page))))
}
/// Each question of a page, and whether its passage starts at the top of the page, without a
/// heading of its own.
fn page_rows(text:&str)->Vec<(String,Value,bool)>{let re=rx(NUMBER);let label=rx(r"(?<![A-Za-z])([A-D])(?:[.．、]\s*|(?=To\s))");let section=rx(HEADING);let marks=re.captures_iter(text).flatten().collect::<Vec<_>>();let mut prev=None;let mut tail=&text[..marks.first().map_or(text.len(),|m|m.get(0).unwrap().start())];let mut passage="";let mut out=Vec::new();let mut top=false;
 for(i,m)in marks.iter().enumerate(){let raw=&text[m.get(0).unwrap().end()..marks.get(i+1).map_or(text.len(),|a|a.get(0).unwrap().start())];let sct=section.find(raw).ok().flatten();let original=&raw[..sct.as_ref().map_or(raw.len(),|m|m.start())];let mut block=original.to_string();let n=m[1].parse::<i64>().unwrap_or(0);
 if prev!=Some(n-1)||!tail.is_empty(){let heading=section.find_iter(tail).flatten().last();top=i==0&&heading.is_none();passage=tail[heading.map_or(0,|a|a.end())..].trim()}prev=Some(n);tail=sct.map_or("",|m|&raw[m.end()..]);
 {let labels=label.captures_iter(original).flatten().collect::<Vec<_>>();if labels.iter().map(|m|&m[1]).collect::<String>()=="BCD"{let pos=labels[0].get(0).unwrap().start();if let Some(front)=rx(r"^([\s\S]+?\?)[ \t]*\n([A-Z][a-z][A-Za-z ,\x27-]{0,100}[.!?])\s*\z").captures(&original[..pos]).ok().flatten(){block=format!("{}\nA. {} {}",&front[1],&front[2],&original[pos..]);}}}
 let labels=label.captures_iter(&block).flatten().collect::<Vec<_>>();if labels.iter().map(|l|&l[1]).collect::<String>()!="ABCD"{continue}
 let stem=block[..labels[0].get(0).unwrap().start()].trim();let stem=&stem[..stem.find('?').map_or(stem.len(),|i|i+1)];let mut opts=json!({});for(j,l)in labels.iter().enumerate(){opts[&l[1]]=json!(block[l.get(0).unwrap().end()..labels.get(j+1).map_or(block.len(),|m|m.get(0).unwrap().start())].split_whitespace().collect::<Vec<_>>().join(" "));}
 if (4..=90).contains(&english(stem).len())&&opts.as_object().unwrap().values().all(|v|(1..=75).contains(&english(v.as_str().unwrap()).len())){out.push((m[1].to_string(),json!({"stem":stem,"passage":passage,"options":opts}),top));}
 }out
}
fn bank_diff(a:&Value,b:&Value)->bool{b.as_object().into_iter().flat_map(|o|o.iter()).any(|(k,v)|english(s(a,k))!=english(v.as_str().unwrap_or("")))}
pub fn reading_items(q:&Value,t:&Value,nums:&BTreeSet<String>,photos:&[&Value])->Result<Value>{
 let sheet=reading_transcript(photos,nums,false);let mut verified=json!({});let mut cropped=json!({});let mut cropped_candidates=HashMap::<String,Vec<Value>>::new();
 if let Some(sheet)=sheet{for(n,i)in sheet["questions"].as_object().into_iter().flat_map(|o|o.iter()).filter(|(n,_)|nums.contains(*n)){let mut bank=visual(i);let v=&t["items"][n];if !truthy(&bank)&&!s(v,"stem").is_empty()&&same_stem(s(i,"stem"),s(v,"stem")){bank=visual(v)}if truthy(&i["visible_options"]){cropped[n]=i.clone();if !matches_visible_options(&bank,&i["visible_options"]){bank=json!({})}}
 if truthy(&bank){verified[n]=sheet_row(sheet,i,&bank);}}
 if !truthy(&sheet["partial"])&&sheet["questions"].as_object().into_iter().flat_map(|o|o.values()).all(|i|truthy(&visual(i))){return Ok(verified)}}
 let mut items=json!({});let mut rows=HashMap::<String,Vec<Value>>::new();let mut ambiguous=HashSet::<String>::new();let cleaned=|p:&Value|list(&q["cleaned_images"]).iter().rev().find(|c|c["image"]==p["image_number"]).map_or("",|c|s(c,"text"));
 let mut open:Option<Open>=None;let mut short=HashMap::<String,Value>::new();
 for p in photos{let mut seen=HashSet::new();for page in [s(p,"text"),cleaned(p)]{if !seen.insert(page)||page.is_empty(){continue}let first=rx(NUMBER).captures(page).ok().flatten().and_then(|m|m[1].parse::<i64>().ok());let before=first.and_then(|first|open.as_ref().filter(|open|goes_on(open,first,page)));
 for(n,mut item,top)in page_rows(page){if !nums.contains(&n)||cropped.get(&n).is_some(){continue}
 rows.entry(n.clone()).or_default().push(item.clone());let before=before.filter(|_|top&&!s(&item,"passage").is_empty());
 if english(s(&item,"passage")).len()+before.map_or(0,|open|english(&open.passage).len())<25{continue}let few=english(s(&item,"passage")).len()<25;
 if page==s(p,"text"){let passage=printed_line_order(s(&item,"passage"),p);item["passage"]=json!(passage);}
 // A passage that starts on the page before was judged by its second half (ticket 903, question 31).
 if let Some(open)=before{item["passage"]=json!(format!("{}\n{}",open.passage,s(&item,"passage")));}
 // Only a line or two of it stand here: another photo, the search or the layout comes first.
 if few{short.entry(n).or_insert(item);continue}
 if let Some(old)=items.get(&n){if english(s(old,"stem"))!=english(s(&item,"stem"))||bank_diff(&old["options"],&item["options"]){ambiguous.insert(n);}}else{items[&n]=item}
 }}
 open=left_open(s(p,"text")).map(|open|Open{passage:printed_line_order(&open.passage,p),..open});}
 let search=if let Some(text)=q["search_result"].as_str(){serde_json::from_str(text).map_err(|e|format!("搜题记录无法解析：{e}"))?}else{q["search_result"].clone()};
 for rec in list(&search["images"]){let Some(photo)=photos.iter().find(|p|p["image_number"]==rec["image"])else{continue};if !truthy(&rec["matches"]){continue}let found=list(&rec["matches"]).iter().map(|m|&m["candidate_id"]).collect::<Vec<_>>();let observed=if truthy(&rec["reading_transcript"]){s(rec,"reading_transcript")}else if truthy(&rec["matched_on"]){cleaned(photo)}else{s(photo,"text")};
 for cand in super::super::keys::candidates_for(rec,Some(t)){let passage=s(cand,"passage");let w=english(passage);if !found.contains(&&cand["hint_id"])||w.len()<25{continue}
 let paper=format!(" {} ",english(&format!("{} {observed}",photos.iter().map(|p|s(p,"text")).collect::<Vec<_>>().join(" "))).join(" "));let anchors=w.chunks_exact(6).map(|w|format!(" {} ",w.join(" "))).collect::<HashSet<_>>();if anchors.iter().filter(|a|paper.contains(*a)).count()<2{continue}
 let aligned=super::align::align(cand,observed);for question in list(&cand["questions"]){let key=string_number(&question["number"]);let a=&aligned["anchors"][key];let n=s(a,"number");if !nums.contains(n)||ambiguous.contains(n){continue}
 let opt=&question["options"];let labels=&a["labels"];let bank=if as_bank(opt)&&labels.as_object().is_some_and(|o|o.len()==4&&"ABCD".chars().all(|c|o.get(&c.to_string()).is_some()&&o.values().any(|v|v.as_str()==Some(&c.to_string())))){let mut out=json!({});for(k,v)in opt.as_object().unwrap(){out[s(labels,k)]=v.clone();}out}else{
 let normalized=|v:&Value|{let mut words=v.as_object().into_iter().flat_map(|o|o.values()).map(|v|english(v.as_str().unwrap_or(""))).collect::<Vec<_>>();words.sort();words};let banks=rows.get(n).into_iter().flatten().filter(|v|english(s(v,"stem"))==english(s(question,"stem"))&&normalized(&v["options"])==normalized(opt)).map(|v|&v["options"]).collect::<Vec<_>>();
 if banks.is_empty()||banks.iter().any(|b|*b!=banks[0]){continue}banks[0].clone()};
 if let Some(pr)=cropped.get(n){if same_stem(s(pr,"stem"),s(question,"stem"))&&matches_visible_options(&bank,&pr["visible_options"]){cropped_candidates.entry(n.to_string()).or_default().push(bank)}continue}
 if let Some(old)=items.get(n){if bank_diff(&old["options"],&bank){ambiguous.insert(n.to_string());}}else{items[n]=json!({"passage":passage,"stem":question["stem"],"options":bank});}
 }}}
 if let Some(sheet)=sheet{for(n,banks)in cropped_candidates{if verified.get(&n).is_none()&&banks.iter().all(|b|b==&banks[0]){verified[&n]=sheet_row(sheet,&cropped[&n],&banks[0]);}}}
 let mut witnesses=rows;witnesses.retain(|n,_|items.get(n).is_none()&&!ambiguous.contains(n));
 for(n,v)in t["items"].as_object().into_iter().flat_map(|o|o.iter()){if nums.contains(n)&&cropped.get(n).is_none()&&!ambiguous.contains(n)&&!s(v,"stem").is_empty(){let bank=visual(v);if truthy(&bank){witnesses.entry(n.clone()).or_default().push(json!({"stem":v["stem"],"options":bank}));}}}
 let blocks=if !witnesses.is_empty()||set(&t["images"]).len()>=2&&items.as_object().unwrap().values().any(|i|s(i,"stem").contains("have in common?")){reading_blocks(q,t)?}else{vec![]};
 let mut bound=HashMap::<String,Vec<Value>>::new();for block in &blocks{for(n,printed)in block["questions"].as_object().into_iter().flat_map(|o|o.iter()){for witness in witnesses.get(n).into_iter().flatten(){if same_stem(printed.as_str().unwrap_or(""),s(witness,"stem")){bound.entry(n.clone()).or_default().push(json!({"passage":block["text"],"stem":witness["stem"],"options":witness["options"]}));}}}}
 for(n,values)in bound{if values.iter().any(|v|v!=&values[0]){continue}if items.get(&n).is_some()&&bank_diff(&items[&n]["options"],&values[0]["options"]){ambiguous.insert(n);}else{items[&n]=values[0].clone();}}
 for(n,item)in short{if items.get(&n).is_none()&&!ambiguous.contains(&n){items[&n]=item;}}
 items.as_object_mut().unwrap().retain(|n,_|!ambiguous.contains(n)&&verified.get(n).is_none());
 compared_biographies(&mut items,photos,&blocks,t);items.as_object_mut().unwrap().extend(verified.as_object().unwrap().clone());Ok(items)
}
fn sheet_row(sheet:&Value,i:&Value,bank:&Value)->Value{json!({"passage":inference_paragraph(&sheet["paragraphs"],s(i,"stem")).map(|r|r.1).unwrap_or_else(||list(&sheet["paragraphs"]).iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")),"stem":i["stem"],"options":bank})}
fn compared_biographies(items:&mut Value,photos:&[&Value],blocks:&[Value],t:&Value){if set(&t["images"]).len()<2||photos.iter().any(|p|p["question_id"].is_null())||photos.iter().filter_map(|p|p["question_id"].as_i64()).collect::<HashSet<_>>().len()!=1{return}
 let common=rx(r"\bWhat (?:do|did) ([A-Z][a-z]+(?: [A-Z][a-z]+){1,3}) and ([A-Z][a-z]+(?: [A-Z][a-z]+){1,3}) have in common\?");let head=rx(r"\b([A-Z][a-z]+(?: [A-Z][a-z]+){1,3})\s*[(（]\s*\d{4}\s*[-–—]\s*\d{4}\s*[)）]");
 for i in items.as_object_mut().unwrap().values_mut(){let Some(m)=common.captures(s(i,"stem")).ok().flatten()else{continue};let names=[m[1].to_string(),m[2].to_string()];let own=english(s(i,"passage"));if own.len()<24{continue}let mut matched=HashSet::new();
 for b in blocks{let text=s(b,"text");let words=format!(" {} ",english(text).join(" "));let Some(at)=words.find(&format!(" {} ",own[..10].join(" ")))else{continue};if !words[at+1..].contains(&format!(" {} ",own[own.len()-10..].join(" "))){continue}
 let h=head.captures_iter(text).flatten().collect::<Vec<_>>();let mut profiles=vec![];let mut found=HashSet::new();for(j,m)in h.iter().enumerate(){if !names.contains(&m[1].to_owned()){continue}found.insert(m[1].to_string());let part=text[m.get(0).unwrap().start()..h.get(j+1).map_or(text.len(),|h|h.get(0).unwrap().start())].trim();if english(part).len()>=20{profiles.push(if yes(r#"[.!?][”"]?\z"#,part){part.into()}else{format!("{part} […]")})}}if profiles.len()==2&&found.len()==2{matched.insert(profiles.join("\n"));}}
 if matched.len()==1{i["passage"]=json!(matched.into_iter().next().unwrap())}}}

