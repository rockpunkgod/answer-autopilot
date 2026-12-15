//! Bind persisted plans to the original messages and keep in-flight results revision scoped.
use super::*;
use crate::{config::{spelling,truthy},cursor::writing_followup as follow,intake_text::question_numbers,planning::{is_objective,is_writing,quoted},service::question_review as scoped,worker::writing};
use answer_vision::{printed_choices,writing::{binding,same}};
use rusqlite::{Connection,params};
use serde_json::json;
pub enum Plan{
    Tasks{tasks:Vec<Value>,missing:String},
    Reply(String),
    Changed,
}
fn stored(db:&Connection,row:&Value,sql:&str,p:impl rusqlite::Params)->Result<bool>{
    let _=row;db.execute(sql,p).map(|v|v!=0).map_err(|e|e.to_string())
}
pub fn bind(ctx:&Review<'_>,q:&mut Value)->Result<Plan>{
    let row=ctx.row;let db=ctx.db;let id=row["id"].as_i64().ok_or("缺少题单编号")?;
    let revision=row["updated_at"].as_f64();
    let read=match &row["plan"]{Value::String(raw)=>serde_json::from_str(raw).unwrap_or_default(),v=>v.clone()};
    let mut tasks=list(&read).to_vec();
    let mut kind=row["kind"].as_str().filter(|v|!v.is_empty()).unwrap_or("其他英语问题").to_string();
    let mut targets=row["targets"].as_str().filter(|v|!v.is_empty()).unwrap_or("全部").to_string();
    let mut context=q["context_plan"].clone();if !context.is_object(){context=json!({});}
    if context.get("catalog_ids").is_none()&&!truthy(&context["manual_kind"])&&truthy(&q["image_catalog"])&&(tasks.iter().any(|t|truthy(&t["images"]))||tasks.is_empty()&&is_objective(&kind)){
        let old=if tasks.is_empty(){vec![json!({"type":kind,"targets":targets,"images":[],"focus":""})]}else{tasks};
        let Some(restored)=legacy::restore(q,&old)else{
            stored(db,row,"UPDATE questions SET status='READY',plan=NULL,next_try_at=0 WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![id,revision])?;
            return Ok(Plan::Changed)
        };
        tasks=restored;kind=s(&tasks[0],"type").into();
        let mut wanted=BTreeSet::new();let mut used=BTreeSet::new();for t in &tasks{wanted.extend(question_numbers(s(t,"targets")).map_err(|e|e.to_string())?);used.extend(set(&t["images"]));}
        if !wanted.is_empty(){targets=wanted.iter().map(u32::to_string).collect::<Vec<_>>().join(",");}
        let catalog=list(&q["image_catalog"]);context["catalog_ids"]=json!(catalog.iter().map(|p|&p["id"]).collect::<Vec<_>>());
        if scoped::followup_batch(q).is_some(){context["scope"]="all_batch".into();}else if context.get("scope").is_none(){context["scope"]="specific".into();}
        context["source_question_ids"]=json!(catalog.iter().filter(|p|p["image_number"].as_i64().is_some_and(|n|used.contains(&n))).filter_map(|p|p["question_id"].as_i64()).collect::<BTreeSet<_>>());
        if !stored(db,row,"UPDATE questions SET plan=?,context_plan=?,kind=?,targets=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![json!(tasks).to_string(),context.to_string(),kind,targets,id,revision])?{return Ok(Plan::Changed)}
        q["context_plan"]=context.clone();ctx.event("INFO","旧照片计划已按原消息和印刷题面重新定位")?;
    }
    let expanded=tasks.iter().map(|t|printed_choices::bind_gap_options(q,t)).collect::<Vec<_>>();
    if expanded!=tasks{
        if !stored(db,row,"UPDATE questions SET plan=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![json!(expanded).to_string(),id,revision])?{return Ok(Plan::Changed)}
        tasks=expanded;
    }
    if tasks.iter().any(|t|truthy(&t["unit"]["paired_from"]["delivered"])){
        let repeat=yes(r"(?:重新|再帮我|再给我|再)(?:批改|批|改|评)",&writing::words(q));let units=tasks.iter().map(|t|t["unit"].clone()).collect::<Vec<_>>();
        let covered=if repeat{BTreeSet::new()}else{follow::already_repaired(db,row,&units,false).map_err(|e|e.to_string())?};
        if !covered.is_empty(){
            if let Some(all)=q["context_plan"]["writing_units"].as_array_mut(){for i in &covered{let old=&units[*i];for u in all.iter_mut().filter(|u|u["origin"]==old["origin"]&&u["unit"]==old["unit"]){u["status"]="already_reviewed".into();}}}
            tasks=tasks.into_iter().enumerate().filter(|(i,_)|!covered.contains(i)).map(|(_,v)|v).collect();
            if tasks.is_empty(){stored(db,row,"UPDATE questions SET status='IGNORED',reason=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params!["同一篇的补充批改已经安排或送达",id,revision])?;return Ok(Plan::Changed)}
            kind=s(&tasks[0],"type").into();targets=s(&tasks[0],"targets").into();
        }
        for t in &mut tasks{if let Some(u)=t.get_mut("unit"){follow::refresh_delivered(db,row,u).map_err(|e|e.to_string())?;}}
    }
    let mut missing=String::new();
    if truthy(&context["writing_missing"])&&!spelling(&context["writing_missing"]).starts_with("请补发图片")&&writing::current_photos(q).iter().all(|p|same::source_photo(p)){
        missing=binding::missing_draft_request(list(&context["writing_units"]),&writing::words(q));
    }
    if tasks.is_empty()&&!missing.is_empty(){
        let Some(task)=typed_essay_for_passage(db,row,q,&context)? else{return Ok(Plan::Reply(missing))};
        tasks=vec![task];missing.clear();
        if !stored(db,row,"UPDATE questions SET plan=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![json!(tasks).to_string(),id,revision])?{return Ok(Plan::Changed)}
        ctx.event("INFO","补发的原题已配上该生先前发来的文字习作，按原题批改")?;
    }
    if tasks.len()<=1&&!tasks.iter().any(|t|truthy(&t["unit"])){
        let mut t=tasks.pop().unwrap_or_else(||json!({"type":kind,"targets":targets,"images":[],"focus":""}));t["type"]=kind.as_str().into();tasks=vec![t];
    }
    let previous_count = tasks.len();
    tasks=quoted::resolve(q,tasks)?;
    if tasks.len() < previous_count
        && let [task] = tasks.as_slice()
        && task["type"] == "阅读理解"
        && truthy(&task["quoted_reading"])
        && !stored(db, row, "UPDATE questions SET plan=?,kind=?,targets=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",
            params![json!(tasks).to_string(),"阅读理解",s(task,"targets"),id,revision])?
    {
        return Ok(Plan::Changed);
    }
    if matches!(s(&context,"scope"),"specific"|"new")&&!truthy(&context["manual_kind"])&&!truthy(&q["resend"]){
        tasks=scoped::restrict_named_tasks(&tasks,&scoped::named_only_numbers(q));tasks=scoped::respect_numbered_questions(q,&tasks,&evidence::VERIFIED);
    }
    if tasks.len()==1&&context["manual_kind"]==kind{tasks[0]["type"]=kind.into();}
    if tasks.iter().any(|t|is_writing(s(t,"type"))&&!truthy(&t["unit"])&&t.get("writing_sources").is_none()){
        let ids=list(&context["source_question_ids"]).iter().filter_map(Value::as_i64).collect::<Vec<_>>();
        binding::bind_writing_tasks(q,&mut tasks,context["scope"].as_str().unwrap_or("specific"),&ids,|q|writing::request_parts(q).into_iter().cloned().collect());
    }
    let mut recovered = BTreeSet::new();
    for task in &mut tasks {
        if answer_vision::writing::followup::restore(q, task) {
            recovered.extend(task["_writing_followup_source"].as_i64());
        }
    }
    if !recovered.is_empty() {
        recovered.extend(set(&context["source_question_ids"]));
        recovered.insert(id);
        context["source_question_ids"] = json!(recovered);
        if context["scope"] == "new" { context["scope"] = "specific".into(); }
        context["catalog_ids"] = json!(list(&q["image_catalog"]).iter().map(|p| &p["id"]).collect::<Vec<_>>());
        if !stored(db, row, "UPDATE questions SET plan=?,context_plan=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?", params![json!(tasks).to_string(), context.to_string(), id, revision])? {
            return Ok(Plan::Changed);
        }
        q["context_plan"] = context;
    }
    // An essay typed as text gets the student's own passage photo from an earlier ticket (AA-178).
    let mut joined=false;
    for t in tasks.iter_mut().filter(|t|is_writing(s(t,"type"))&&!truthy(&t["unit"])){
        let sources=list(&t["writing_sources"]).to_vec();
        let drafts=sources.iter().filter(|b|b["role"]=="draft").collect::<Vec<_>>();
        if drafts.is_empty()||sources.iter().any(|b|b["role"]=="prompt"){continue}
        let Some(essay)=drafts.iter().map(|b|typed_text(q,b)).collect::<Option<Vec<_>>>().map(|v|v.join("\n"))else{continue};
        let kind=s(t,"type").to_owned();
        let Some(page)=crate::worker::essay_history::prompt_for_typed_draft(db,row,q,&kind,&essay).map_err(|e|e.to_string())? else{continue};
        let Some(pid)=page["id"].as_i64()else{continue};
        let mut sources=sources;sources.push(json!({"role":"prompt","id":pid,"span":[0,s(page,"text").chars().count()]}));
        t["writing_sources"]=json!(sources);
        if let Some(n)=page["image_number"].as_i64()&&!list(&t["images"]).iter().any(|v|v.as_i64()==Some(n)){
            let mut images=list(&t["images"]).to_vec();images.push(n.into());t["images"]=json!(images);
        }
        joined=true;
    }
    if joined{
        if !stored(db,row,"UPDATE questions SET plan=? WHERE id=? AND status='ANSWERING' AND updated_at IS ?",params![json!(tasks).to_string(),id,revision])?{return Ok(Plan::Changed)}
        ctx.event("INFO","文字习作已配上该生先前发的原题照片")?;
    }
    Ok(Plan::Tasks{tasks,missing})
}
/// A writing source that is text the student typed in this ticket or an earlier one.
fn typed_text(q:&Value,b:&Value)->Option<String>{
    let id=b["id"].as_i64()?;
    let part=list(&q["parts"]).iter().chain(list(&q["history"]).iter().flat_map(|h|list(&h["parts"]))).find(|p|p["id"].as_i64()==Some(id)&&p["kind"]=="text")?;
    let from=b["span"][0].as_u64().unwrap_or(0) as usize;
    let to=b["span"][1].as_u64().map_or(usize::MAX,|v|v as usize);
    Some(s(part,"text").chars().skip(from).take(to.saturating_sub(from)).collect())
}
/// Only a passage came, for an essay the student typed out earlier and that was reviewed without
/// it (ticket 811): review that essay against this passage instead of asking for it again (AA-178).
fn typed_essay_for_passage(db:&Connection,row:&Value,q:&Value,context:&Value)->Result<Option<Value>>{
    let id=row["id"].as_i64();
    let units=list(&context["writing_units"]).iter().filter(|u|u["origin"].as_i64()==id).collect::<Vec<_>>();
    let [unit]=units.as_slice() else{return Ok(None)};
    if truthy(&unit["source_draft"])||!truthy(&unit["source_prompt"]){return Ok(None)}
    let kind=s(unit,"kind").to_owned();
    let pages=list(&unit["source_prompt"]).iter().filter_map(|r|r[0].as_i64()).collect::<Vec<_>>();
    let texts=pages.iter().map(|n|list(&q["parts"]).iter().find(|p|p["id"].as_i64()==Some(*n)).map(|p|s(p,"text").to_owned())).collect::<Option<Vec<_>>>();
    let Some(texts)=texts else{return Ok(None)};
    let Some((essay,length))=crate::worker::essay_history::typed_draft_for_prompt(db,row,&kind,&texts.join("\n")).map_err(|e|e.to_string())? else{return Ok(None)};
    let mut sources=pages.iter().zip(&texts).map(|(n,t)|json!({"role":"prompt","id":n,"span":[0,t.chars().count()]})).collect::<Vec<_>>();
    sources.push(json!({"role":"draft","id":essay,"span":[0,length]}));
    for p in writing::request_parts(q).into_iter().filter(|p|p["kind"]=="text"){
        sources.push(json!({"role":"request","id":p["id"],"span":[0,s(p,"text").chars().count()]}));
    }
    let images=list(&unit["prompt"]).iter().filter_map(|r|r[0].as_i64()).collect::<Vec<_>>();
    let focus=if kind=="读后续写"{"学生补发了上一单那篇文字习作的原题。对照原题批改那篇习作：先核对情节、人物与原文和两段开头语是否接得上，再给评价和分数；上一单已改过的语言问题不再重复。"}else{"学生补发了上一单那篇文字习作的题目。对照题目要求批改那篇习作：先核对要点是否齐全、格式和语气是否得当，再给评价和分数；上一单已改过的语言问题不再重复。"};
    Ok(Some(json!({"type":kind,"material":unit["label"],"targets":"全部","images":images,"focus":focus,"writing_sources":sources})))
}
