//! Only compare a reference answer when the printed number and option mapping support it.
use super::*;
use crate::{config::truthy,planning::quoted::review_kind,cursor::fingerprint::{shared_run,text_key}};
use serde_json::json;
use std::collections::{HashMap,HashSet};
fn material_words(text:&str)->HashSet<String>{const STOP:&str=" paragraph question reading passage text article what with about from when which that this they their does have underlined words following according ";words(r"[A-Za-z]{4,}|\b(?:19|20)\d{2}\b",text).into_iter().filter(|s|!STOP.contains(&format!(" {s} "))).collect()}
pub fn for_task(e:&Value,t:&Value,multipart:bool)->bool{
    if e["print_fragment"]==true && !list(&t["images"]).is_empty() && !list(&t["images"]).contains(&e["image"]){return false}
    if truthy(&e["task_materials"])&&!list(&e["task_materials"]).contains(&t["material"]){return false}if !truthy(&e["supplemental"])&&!truthy(&e["mixed_page"]){return true}
    if !truthy(t){return false}let material=either(s(t,"checked_section"),s(t,"material"));let kind=s(e,"paper_kind");if !kind.is_empty()&&kind!=review_kind(t){return false}
    let mut names=material_words(material.split(['（','(']).next().unwrap_or(""));if names.len()<2{names=material_words(material)}
    let title=s(e,"verified_title");let mixed=truthy(&e["mixed_page"]);let imgs=list(&t["images"]).len();
    if !title.is_empty(){return material.to_lowercase().contains(&title.to_lowercase())||names.intersection(&material_words(title)).count()>=2||names.is_empty()&&!mixed&&!kind.is_empty()&&imgs==1}
    if !kind.is_empty()&&(!mixed||truthy(&e["unique_kind"]))&&imgs==1&&s(t,"targets").contains("全部可见"){return true}
    if !(multipart||truthy(&t["_multipart"])||mixed||names.len()>=2){return true}
    let printed=material_words(either(s(e,"scope_passage"),either(s(e,"passage"),s(e,"text"))));names.intersection(&printed).count()>=2
}
fn either<'a>(v:&'a str,fallback:&'a str)->&'a str{if v.is_empty(){fallback}else{v}}
pub fn task_references<'a>(q:&'a Value,t:&Value)->Vec<&'a Value>{list(&q["references"]).iter().filter(|r|for_task(r,t,false)).collect()}
pub fn candidates_for<'a>(record:&'a Value, task:Option<&Value>)->Vec<&'a Value>{
    let mut matches=HashMap::new();
    for item in list(&record["matches"]){matches.insert(item["candidate_id"].as_str(),item);}
    let mut out=Vec::new();
    for field in ["candidates","bank_candidates"]{for candidate in list(&record[field]){
        if !candidate.is_object(){continue}
        if list(&record["print_only"]).iter().any(|r|r["candidate_id"]==candidate["hint_id"]){continue}
        if let Some(task)=task{
            let scope=matches.get(&candidate["hint_id"].as_str()).copied();
            let bank=field=="bank_candidates"||s(candidate,"hint_id").starts_with("bank:");
            if bank&&scope.is_none(){continue}
            if let Some(scope)=scope{
                let legacy;
                let actual=if bank&&!truthy(&scope["supplemental"])&&!truthy(&scope["mixed_page"]){
                    legacy={let mut row=candidate.clone();row["supplemental"]=json!(true);row["mixed_page"]=json!(matches.len()>1);row["paper_kind"]=candidate["verified_kind"].clone();row};
                    &legacy
                }else{scope};
                if !for_task(actual,task,false){continue}
            }
        }
        out.push(candidate);
    }}
    out
}
pub fn bind_task_evidence(q:&mut Value,tasks:&[Value]){
    let mut bindings=HashMap::<(i64,String),Value>::new();
    for r in q.get_mut("references").and_then(Value::as_array_mut).into_iter().flatten(){
        if truthy(&r["keyword_verified"]){continue}if let Some(m)=r.as_object_mut(){m.shift_remove("task_materials");}
        let image=r["image"].as_i64().unwrap_or_default();let peers:Vec<_>=tasks.iter().filter(|t|set(&t["images"]).contains(&image)).collect();
        if truthy(&r["supplemental"])||truthy(&r["mixed_page"])||peers.iter().map(|t|s(t,"material")).collect::<HashSet<_>>().len()<2||peers.iter().any(|t|s(t,"material").is_empty()){continue}
        let txt=s(r,"text");let print=text_key(txt);let cont=yes("根据.{0,35}段落开头语.{0,15}续写",&txt.chars().take(120).collect::<String>());
        let names:Vec<_>=peers.into_iter().filter(|t|{let title=rx(r"[（(]|\.\.\.|…").find(s(t,"material")).ok().flatten().map(|m|&s(t,"material")[..m.start()]).unwrap_or_else(||s(t,"material"));
            let phrase=text_key(&words("[A-Za-z0-9]+",title).join(" "));let quote=rx(r#"["“]([^"”]{8,100})["”]"#).captures_iter(title).flatten().any(|m|{let v=text_key(&m[1]);v.chars().count()>=12&&m[1].split_whitespace().count()>=3&&print.contains(&v)});
            phrase.len()>=12&&print.contains(&phrase)||quote||cont&&review_kind(t)=="读后续写"}).map(|t|s(t,"material")).collect();
        if names.is_empty(){continue}r["task_materials"]=json!(names);if let Some(cid)=r["candidate_id"].as_str(){bindings.insert((image,cid.into()),json!(names));}
    }
    fn apply(r:&mut Value,img:i64,bindings:&HashMap<(i64,String),Value>){if let Some(m)=r.as_object_mut(){m.shift_remove("task_materials");}if let Some(v)=bindings.get(&(img,s(r,"candidate_id").to_owned())){r["task_materials"]=v.clone();}}
    if let Some(rows)=q.get_mut("search_result").and_then(|r|r.get_mut("images")).and_then(Value::as_array_mut){for row in rows{let img=row["image"].as_i64().unwrap_or_default();if let Some(records)=row.get_mut("matches").and_then(Value::as_array_mut){for r in records{apply(r,img,&bindings)}}}}
    if let Some(keys)=q.get_mut("answer_keys").and_then(Value::as_array_mut){for r in keys{apply(r,r["image"].as_i64().unwrap_or_default(),&bindings)}}
}
pub fn parse_key(raw:&str)->Value{
    let text=rx("<[^>]+>").replace_all(raw," ");let mut out=json!({});
    for cap in rx(r"(\d{1,3})\s*[-~—–]\s*(\d{1,3})\s*[:：.．]?\s*([A-Ga-g]{2,})").captures_iter(&text).flatten(){let a=cap[1].parse::<i64>().unwrap_or_default();let b=cap[2].parse::<i64>().unwrap_or_default();if (b-a+1)==cap[3].len() as i64{for(i,c)in cap[3].to_ascii_uppercase().chars().enumerate(){out[(a+i as i64).to_string()]=json!(c.to_string());}}}
    for cap in rx(r"(?<![\d\-–—~])(\d{1,3})\s*[.、．:：)）]\s*([^；;\n]+?)(?=\s*(?:[；;\n]|\s\d{1,3}\s*[.、．:：)）]|$))").captures_iter(&text).flatten(){let n=cap[1].parse::<i64>().unwrap_or_default().to_string();let val=cap[2].trim_matches([' ',',','，','。']);if out.get(&n).is_none()&&!val.is_empty()&&val.chars().count()<=60{out[n]=json!(val)}}out
}
fn key_value(raw:&str)->String{rx(r"^\s*【答案】\s*").replace(raw,"").trim().to_owned()}
fn letter(raw:&str)->String{let v=key_value(raw).to_ascii_uppercase();if v.len()==1&&matches!(v.as_bytes()[0],b'A'..=b'G'){v}else{String::new()}}
pub fn answer_same(a:&str,b:&str)->bool{let norm=|s:&str|words(r"[a-z0-9]+(?:['-][a-z0-9]+)*",&key_value(s).to_lowercase().replace('’',"'"));let a=norm(a);!a.is_empty()&&a==norm(b)}
pub fn answer_fits(ours:&str,reference:&str,grammar:bool)->bool{
    let norm=|s:&str|key_value(s).to_lowercase().replace('／',"/").replace('’',"'");let a=norm(ours);let b=norm(reference);let re=rx(r"/|或者|或|\s+or\s+");if !grammar||!(re.is_match(&a).unwrap_or(false)||re.is_match(&b).unwrap_or(false)){return answer_same(ours,reference)}
    let choices:HashSet<_>=re.split(&a).flatten().map(str::trim).collect();let allowed:HashSet<_>=re.split(&b).flatten().map(str::trim).collect();
    if choices.union(&allowed).any(|s|!yes(r"^[a-z]+(?:['-][a-z]+)*\z",s)||(s.len()==1&&!matches!(*s,"a"|"i"))){return a==b}choices.is_subset(&allowed)
}
pub fn summary_answers(summary:&str,grammar:bool)->Value{let mut out=json!({});for(n,l,w)in crate::segments::summary_items(summary,false,grammar,false).unwrap_or_default(){let digits=n.chars().filter(char::is_ascii_digit).collect::<String>();if let Ok(n)=digits.parse::<i64>()&&w!="待定"&&!(l.is_empty()&&w.is_empty()){out[n.to_string()]=json!(either(&l,&w).trim());}}out}
pub fn key_conflicts(summary:&str,key:&Value,grammar:bool)->Option<Value>{
    let mine=summary_answers(summary,grammar);if !truthy(&mine)||!truthy(key){return None}
    let (original,paper)=if let Some(k)=key.get("key"){(parse_key(k.as_str().unwrap_or("")),&key["student_key"])}else{(key.clone(),&Value::Null)};
    if !truthy(&original){return None}
    let mut pairs=vec![];let mut wrong=vec![];let mut absent=vec![];let mut unverified=vec![];
    let originals:Vec<_>=original.as_object().into_iter().flat_map(|m|m.values()).map(|v|letter(v.as_str().unwrap_or(""))).collect();
    let letters:HashSet<_>=originals.iter().filter(|v|!v.is_empty()).collect();let comparable=!truthy(&key["located_only"])&&letters.len()>=2&&originals.iter().all(|s|!s.is_empty());
    for n in number_keys(&mine){let a=s(&mine,&n);let id=n.parse::<i64>().unwrap();if let Some(v)=paper.get(&n){let triple=json!([id,a,v]);pairs.push(triple.clone());if !answer_fits(a,v.as_str().unwrap_or(""),grammar){wrong.push(triple)}}else{unverified.push(id);let l=letter(a);if comparable&&!l.is_empty()&&!letters.contains(&l){absent.push(json!([id,a]));}}}
    Some(json!({"aligned":!pairs.is_empty(),"agree":pairs.len()-wrong.len(),"pairs":pairs,"wrong":wrong,"absent":absent,"unverified":unverified}))
}
pub fn key_check(summary:&str,key:&Value,grammar:bool)->Option<String>{
    let v=key_conflicts(summary,key,grammar)?;let mut details=vec![];
    let pairs=list(&v["pairs"]);if !pairs.is_empty(){details.push(format!("已定位第{}题，一致 {}/{}",pairs.iter().map(|p|p[0].to_string()).collect::<Vec<_>>().join("、"),v["agree"],pairs.len()));}
    let wrong=list(&v["wrong"]);if !wrong.is_empty(){details.push(format!("不一致：{}",wrong.iter().map(|p|format!("第{}题 讲解 {}，作业帮 {}",p[0],p[1].as_str().unwrap_or(""),p[2].as_str().unwrap_or(""))).collect::<Vec<_>>().join("；")));}
    let missing=list(&v["unverified"]);if !missing.is_empty(){details.push(format!("第{}题缺少题号或选项定位，未核对",missing.iter().map(Value::to_string).collect::<Vec<_>>().join("、")));}
    let absent=list(&v["absent"]);if !absent.is_empty(){details.push(format!("{} 不在该版本原题答案里",absent.iter().map(|p|format!("第{}题 {}",p[0],p[1].as_str().unwrap_or(""))).collect::<Vec<_>>().join("、")));}Some(format!("作业帮答案核对：{}",details.join("；")))
}
pub fn task_keys<'a>(q:&'a Value,t:&Value)->(Vec<&'a Value>,Option<&'a Value>,String){
    let imgs=set(&t["images"]);let strip=|s:&str|s.to_lowercase().chars().filter(char::is_ascii_lowercase).collect::<String>();let wanted=strip(s(t,"material")).chars().take(40).collect::<String>();
    let same=|k:&Value|wanted.len()>=12&&strip(s(k,"passage")).contains(&wanted);
    let chosen:Vec<_>=list(&q["answer_keys"]).iter().filter(|k|if imgs.is_empty(){same(k)}else{k["image"].as_i64().is_some_and(|i|imgs.contains(&i))}).collect();
    let parsed:Vec<_>=chosen.iter().copied().filter(|k|truthy(&parse_key(s(k,"key")))&&for_task(k,t,false)).collect();
    let mut own:Vec<_>=parsed.iter().copied().filter(|k|same(k)||truthy(&k["mixed_page"])||truthy(&k["task_materials"])).collect();
    if own.is_empty()&&chosen.len()==1&&let Some(&k)=parsed.first(){let mut supplementary=k.clone();supplementary["supplemental"]=json!(true);if (s(k,"passage").is_empty()||wanted.is_empty())&&!truthy(&t["_multipart"])||for_task(&supplementary,t,false){own.push(k)}}
    if own.len()>1{let primary:Vec<_>=own.iter().copied().filter(|k|!truthy(&k["located_only"])).collect();if let [p]=primary.as_slice()&&own.iter().all(|k|std::ptr::eq(*k,*p)||k.get("scope_passage").unwrap_or(&k["passage"])==p.get("scope_passage").unwrap_or(&p["passage"])){own=primary}}
    if let [p]=own.as_slice(){let text=text_key(s(p,"passage"));let mut found=vec![*p];found.extend(parsed.iter().copied().filter(|k|!std::ptr::eq(*k,*p)&&truthy(&k["student_key"])&&k["image"]==p["image"]&&shared_run(&text,&text_key(s(k,"passage")))>=100));return(found,Some(*p),s(p,"analysis").into())}
    (parsed,None,String::new())
}

