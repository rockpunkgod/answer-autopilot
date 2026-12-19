//! Independent votes compare the printed question, paper correction and aligned references.
use super::{*,keys::*,evidence::{reading_transcript,supporting_quote}};
use crate::{config::truthy,planning::{is_objective,quoted::review_kind},service::question_review::unpictured_method_question};
use serde_json::json;
use std::collections::{BTreeMap,BTreeSet,HashMap};
pub fn corrections(q:&Value,t:&Value,verified_only:bool)->Value{
    if unpictured_method_question(q,t){return json!({})}
    let imgs=set(&t["images"]);let photos:Vec<_>=list(&q["image_catalog"]).iter().filter(|p|!p["id"].is_null()&&(imgs.is_empty()||p["image_number"].as_i64().is_some_and(|i|imgs.contains(&i)))).collect();
    let ids:BTreeSet<_>=photos.iter().filter_map(|p|p["id"].as_i64()).collect();let mut found:BTreeMap<i64,BTreeSet<String>>=BTreeMap::new();let grading=task_grading(q,t);
    for rec in list(&grading["images"]){if !ids.is_empty()&&rec["message_id"].as_i64().is_none_or(|i|!ids.contains(&i)){continue}for mat in list(&rec["materials"]){
        if is_objective(s(t,"type"))&&is_objective(s(mat,"type"))&&mat["type"]!=t["type"]{continue}
        for it in list(&mat["items"]){if verified_only&&!truthy(&rec["original_review"])&&!truthy(&it["paired_mark_verified"]){continue}let l=s(it,"correction").trim_matches([' ','.']);let n=it["number"].as_i64().or_else(||s(it,"number").parse().ok());
            let red=if t["type"]=="语法填空"{super::red_words::fill(l,s(it,"hint"))}else{yes("^[A-G]$",l).then(||l.to_owned())};
            if it["mark"]=="错"&&let Some(red)=red&&let Some(n)=n{found.entry(n).or_default().insert(red);}}
    }}
    let targets=evidence::missing_targets(s(t,"targets"),"");let mut out=json!({});for(n,ls)in &found{if ls.len()==1{out[n.to_string()]=json!(ls.first().unwrap());}}
    if verified_only{let wanted=crate::intake_text::question_numbers(s(t,"targets")).unwrap_or_default().into_iter().map(|n|n.to_string()).collect();
        if let Some(sheet)=reading_transcript(&photos,&wanted,false){for(n,l)in sheet["reviewed_marks"].as_object().into_iter().flatten(){if found.get(&n.parse().unwrap_or(-1)).is_none_or(|ls|ls.len()==1&&ls.contains(l.as_str().unwrap_or(""))){out[n]=l.clone();}}}
    }else{for(n,it)in super::cloze::reviewed_items(q,t).as_object().into_iter().flatten(){out[n]=it[0].clone();}}
    // Two more readings of the page: their letter replaces the first reading, and a
    // correction neither of them found is dropped.
    for(n,l)in t["_red_seen"].as_object().into_iter().flatten(){match l.as_str(){Some(crate::brain::marks::NONE)=>{out.as_object_mut().unwrap().shift_remove(n);},Some(l)if !l.is_empty()=>out[n]=json!(l),_=>{}}}
    // A change of pen is an opinion for the judge, never a verified correction (AA-207).
    if !verified_only{for(n,l)in t["_pen_seen"].as_object().into_iter().flatten(){if out.get(n).is_none(){out[n]=l.clone();}}}
    if !targets.is_empty(){out.as_object_mut().unwrap().retain(|n,_|targets.contains(n))}out
}
fn task_grading<'a>(q:&'a Value,t:&Value)->Value{
    // The planner may limit the task to a particular exercise on a multi-material photo.
    super::evidence::task_grading(q,t)
}
pub fn settled_by_two(a:&Value,b:&Value,ours:&Value)->bool{
    truthy(a)&&truthy(b)&&number_keys(ours).iter().all(|n|a.get(n).is_some()&&b.get(n).is_some()&&answer_same(a[n][0].as_str().unwrap_or(""),b[n][0].as_str().unwrap_or("")))
}
pub fn key_note(q:&Value,t:&Value,summary:&str)->String{
    if !is_objective(s(t,"type"))||!truthy(&q["answer_keys"])||summary.is_empty(){return String::new()}
    let (chosen,own,_)=task_keys(q,t);let mut notes=vec![];
    for k in chosen{let mut v=k.clone();if !own.is_some_and(|o|std::ptr::eq(o,k)){v["located_only"]=json!(true)}if let Some(note)=key_check(summary,&v,t["type"]=="语法填空")&&!notes.contains(&note){notes.push(note)}}
    notes.join("；")
}
fn student_reason(vote: &Value) -> Option<&str> {
    let reason = array_s(vote, 1).trim().trim_end_matches(['。', '！', '.', '!']);
    let quote = array_s(vote, 2);
    let basis = reason.strip_prefix(&format!("“{quote}”")).unwrap_or(reason).trim();
    if matches!(basis, "" | "同上" | "略" | "无" | "一句话理由") || ["复核","投票","判定","模型","系统","程序","作业帮","资料","待定"]
        .iter().any(|word| reason.contains(word)) {
        return None;
    }
    Some(reason)
}
pub fn explain_paper_conflicts(ctx: &Review, body: &mut String, summary: &str, t: &Value) -> Result<()> {
    let answers = summary_answers(summary, false);
    let chapter = if ctx.total > 1 {
        let ordinals = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"];
        let ordinal = ordinals.get(ctx.index.saturating_sub(1)).map_or_else(|| ctx.index.to_string(), |s| s.to_string());
        format!("第{ordinal}篇")
    } else {
        String::new()
    };
    let mut disclosed = Vec::new();
    let mut notes = Vec::new();
    for n in number_keys(&t["_paper_conflicts"]) {
        let conflict = &t["_paper_conflicts"][&n];
        let mark = s(conflict, "mark");
        let answer = s(&answers, &n);
        if !matches!(answer.as_bytes(), [b'A'..=b'G']) || mark == answer { continue; }
        let vote = &conflict["vote"];
        let note = if vote[0] == answer {
            let (explanation, ask) = if let Some(reason) = student_reason(vote) {
                let ask = if !supporting_quote(&t["_semantic_items"][&n], array_s(vote, 2)).is_empty() {
                    "把这句原文拿去"
                } else {
                    "拿这题去"
                };
                (format!("：{reason}。"), ask)
            } else {
                ("，理由就是上面讲的那几句。".to_owned(), "拿这题去")
            };
            format!("{chapter}第{n}题你订正的是 {mark}，我上面讲的是 {answer}。我又对着原文看了一遍，还是 {answer} 更说得通{explanation}如果老师讲的是 {mark}，可以{ask}问问老师，看看是哪里理解不一样。")
        } else {
            format!("{chapter}第{n}题你订正的是 {mark}，我上面是按 {answer} 讲的。这题我拿不太准，你把这段原文和 {mark}、{answer} 两个选项拿去问问老师，以老师讲的为准。")
        };
        if !body.contains(&note) {
            notes.push(note);
            disclosed.push(format!("{chapter}第{n}题（订正 {mark}，讲 {answer}）"));
        }
    }
    if notes.is_empty() { return Ok(()); }
    body.push_str("\n\n");
    body.push_str(&notes.join(""));
    ctx.event("WARN", &format!("答案核对：已向学生说明与订正不同：{}", disclosed.join("、")))
}
fn before(answers:&Value)->String{number_keys(answers).iter().map(|n|format!("第{n}题 {}",s(answers,n))).collect::<Vec<_>>().join("，")}
fn array_s(v:&Value,i:usize)->&str{v.get(i).and_then(Value::as_str).unwrap_or_default()}
fn alike(a:&Value,b:&Value,grammar:bool)->bool{a==b||grammar&&answer_fits(a.as_str().unwrap_or(""),b.as_str().unwrap_or(""),true)}
pub fn check(ctx:&Review<'_>,model:&mut dyn Models,q:&Value,t:&mut Value,body:&str,summary:&str,disputes:&Value)->Result<Option<String>>{
    let method=t["type"]=="客观题方法"&&truthy(disputes)&&is_objective(review_kind(t));let grammar=t["type"]=="语法填空";
    t.as_object_mut().unwrap().shift_remove("_paper_conflicts");
    t.as_object_mut().unwrap().shift_remove("_picture_upheld");
    if !(is_objective(s(t,"type"))||method)||summary.is_empty(){return Ok(None)}
    let original=summary_answers(summary,grammar);let mut ours=original.clone();let mut disputed=disputes.clone();let mut sum=summary.to_owned();
    let events=super::repairs::reading_events(q,t);if truthy(&events){let (b,sm,settled)=super::repairs::repair_reading_events(body,summary,&events,crate::intake_text::question_numbers(s(t,"targets")).unwrap_or_default().len()==1);
        if !settled.is_empty()&&b==body&&sm==summary{for n in settled{ours.as_object_mut().unwrap().shift_remove(&n);if let Some(m)=disputed.as_object_mut(){m.shift_remove(&n);}}sum=ours.as_object().unwrap().iter().map(|(n,a)|format!("{n} {}",a.as_str().unwrap_or(""))).collect::<Vec<_>>().join("，");}}
    if !truthy(&ours){return Ok(None)}
    let print=super::cloze::reviewed_items(q,t);
    let red=corrections(q,t,false);
    let corrected:Vec<_>=number_keys(&red).into_iter().filter(|n|ours.get(n).is_some()&&!super::semantic::picture::agrees(s(&ours,n),s(&red,n),grammar)&&!answer_same(s(&ours,n),s(&red,n))).collect();
    // Read twice from the page, a correction outranks every opinion; read once and
    // not confirmed, it is no more than an opinion itself (AA-194).
    let seen=|n:&String,firm:bool|t["_red_seen"][n.as_str()].as_str().is_some_and(|l|l.is_empty()!=firm);
    let firm:BTreeSet<String>=corrected.iter().filter(|n|seen(n,true)).cloned().collect();
    // A letter rewritten with another pen is one as well (AA-207).
    let pens:BTreeSet<String>=corrected.iter().filter(|n|t["_pen_seen"].get(n.as_str()).is_some()&&!firm.contains(*n)).cloned().collect();
    let unsure:BTreeSet<String>=corrected.iter().filter(|n|seen(n,false)||pens.contains(*n)).cloned().collect();
    if !grammar {
        for n in corrected.iter().filter(|n|!unsure.contains(*n)) { t["_paper_conflicts"][n] = json!({"mark":red[n]}); }
    }
    if truthy(&print)&&number_keys(&ours).iter().all(|n|print.get(n).is_some()){return super::cloze::check_reviewed(ctx,model,q,t,body,&sum,&print,&ours)}
    let mut sourced:BTreeSet<_>=corrected.iter().cloned().collect();let mut red_lines=vec![];let mut lines=vec![];let mut said=vec![];
    if !corrected.is_empty(){red_lines.push(format!("这张卷子题旁的手写订正为{}，已有答案是{}。按题干与原文核实订正是否成立。",corrected.iter().map(|n|format!("第{n}题 {}",s(&red,n))).collect::<Vec<_>>().join("、"),corrected.iter().map(|n|s(&ours,n)).collect::<Vec<_>>().join("、")));
        if !pens.is_empty(){red_lines.push(format!("第{}题的订正是划掉原来的字母、换了另一支笔写的，多半是对过答案之后改的。",pens.iter().cloned().collect::<Vec<_>>().join("、")));}
        said.push(format!("卷面手写订正 {}",corrected.iter().map(|n|format!("{n}{}",s(&red,n))).collect::<Vec<_>>().join("、")));}
    let (chosen,own,mut analysis)=task_keys(q,t);let verified_keys=super::cloze::reference_keys(q,t);let checks:Vec<_>=chosen.into_iter().chain(list(&verified_keys)).filter_map(|k|Some((k["image"].as_i64(),key_conflicts(&sum,k,grammar)?))).collect();
    // On a corrected question an aligned key either disputes our answer (reported below)
    // or agrees with us and disputes the handwritten correction.
    let mut key_questions: BTreeSet<_> = checks.iter().flat_map(|(_, check)| list(&check["pairs"]))
        .map(|pair| pair[0].to_string()).collect();
    let mut values:Vec<((i64,String),Vec<String>)>=vec![];for (img,check) in &checks{let Some(i)=img else{continue};for p in list(&check["pairs"]){let n=p[0].to_string();let refval=array_s(p,2);if let Some((_,v))=values.iter_mut().find(|(key,_)|key==&(*i,n.clone())){if !v.iter().any(|x|answer_same(x,refval)){v.push(refval.into());}}else{values.push(((*i,n),vec![refval.into()]));}}}
    let variances:Vec<_>=values.into_iter().filter(|((_,n),v)|v.len()>1&&!(grammar&&v.iter().all(|x|answer_fits(s(&ours,n),x,true)))).collect();let differing:BTreeSet<_>=variances.iter().map(|(k,_)|k.clone()).collect();
    for((i,n),vs)in &variances{sourced.insert(n.clone());let note=format!("图片{i}第{n}题各已定位来源分别给出 {}",vs.join("、"));lines.push(format!("{note}。请按这一空的原文和本卷选项判定。"));said.push(format!("作业帮已定位来源分歧 {note}"));}if !variances.is_empty(){analysis.clear();}
    for (img,check)in &checks{let wrong:Vec<_>=list(&check["wrong"]).iter().filter(|p|img.is_none_or(|i|!differing.contains(&(i,p[0].to_string())))).collect();if wrong.is_empty(){continue}sourced.extend(wrong.iter().map(|v|v[0].to_string()));
        lines.push(format!("作业帮找到的原题{}，已有答案是{}。",wrong.iter().map(|p|format!("第{}题是 {}",p[0],array_s(p,2))).collect::<Vec<_>>().join("、"),wrong.iter().map(|p|array_s(p,1)).collect::<Vec<_>>().join("、")));
        said.push(format!("作业帮原题答案 {}",wrong.iter().map(|p|format!("{}{}",p[0],array_s(p,2))).collect::<Vec<_>>().join("、")));
    }
    if lines.is_empty()&&let Some(primary)=own&&let Some(check)=key_conflicts(&sum,primary,grammar)&&!list(&check["absent"]).is_empty(){let absent=list(&check["absent"]);sourced.extend(absent.iter().map(|p|p[0].to_string()));let parsed=parse_key(s(primary,"key"));let order=number_keys(&parsed).iter().map(|n|s(&parsed,n)).collect::<Vec<_>>().join("、");let mine=absent.iter().map(|p|array_s(p,1)).collect::<Vec<_>>().join("、");
        key_questions.extend(absent.iter().map(|p|p[0].to_string()));
        lines.push(format!("作业帮找到的这篇原题（另一个版本，空的个数和学生试卷不同，题号对不上）答案依次是 {order}。已有答案的 {mine} 都不在其中。"));said.push(format!("作业帮原题答案依次是 {order}，讲解的 {mine} 都不在其中"));}
    // Evidence ranks: a matched original key or the correction on the paper, then any
    // model's second opinion. An opinion cannot reopen an answer they support (AA-193).
    let mut backed:BTreeSet<String>=number_keys(&red).into_iter().filter(|n|ours.get(n).is_some()&&!corrected.contains(n)).collect();
    let mut key_backed:BTreeSet<String>=BTreeSet::new();
    for (img,check) in &checks{let wrong=list(&check["wrong"]);key_backed.extend(list(&check["pairs"]).iter().filter(|p|!wrong.contains(p)).map(|p|p[0].to_string()).filter(|n|img.is_none_or(|i|!differing.contains(&(i,n.clone())))));}
    backed.extend(key_backed.iter().cloned());
    for n in corrected.iter().filter(|n|key_backed.contains(*n)){red_lines.push(format!("作业帮找到的原题第{n}题也是 {}，和已有答案相同。",s(&ours,n)));}
    for n in backed.iter().filter(|n|!sourced.contains(*n)){if disputed.as_object_mut().is_some_and(|m|m.shift_remove(n).is_some()){t["_picture_upheld"][n]="source".into();}}
    if lines.is_empty()&&red_lines.is_empty()&&!truthy(&disputed){return Ok(None)}
    let keyed=!lines.is_empty();let semantic_only=truthy(&disputed)&&lines.is_empty()&&red_lines.is_empty();let mut evidence=red_lines;if analysis.is_empty()||checks.iter().any(|(_,f)|truthy(&f["wrong"])){evidence.extend(lines)}
    if truthy(&print){evidence.push(super::cloze::verified_notes(q,t))}if list(&verified_keys).iter().any(|k|k["image"].as_i64().is_some_and(|i|number_keys(&k["student_key"]).iter().any(|n|differing.contains(&(i,n.clone()))))){evidence.push(super::cloze::verified_notes(q,t))}
    let mut semantic_numbers=BTreeSet::new();if let Some(m)=disputed.as_object(){let mut named=vec![];for(n,v)in m{if !sourced.contains(n){semantic_numbers.insert(n.clone());}else if truthy(&v["picture"]){continue}if truthy(&v["direct"])&&truthy(&v["picture"]){named.push(format!("{n}{}",s(v,"letter")));continue}evidence.push(format!("第{n}题另一种原文解读{} {}。所引原文：“{}”。理由：{}。独立核实原句所指、题干要求与两个选项；该解读也可能有误。",if grammar{"填"}else{"选"},s(v,"letter"),s(v,"quote"),s(v,"reason")));named.push(format!("{n}{}",s(v,"letter")));}if !named.is_empty(){said.push(format!("原文语义复核 {}",named.join("、")));}}
    ours.as_object_mut().unwrap().retain(|n,_|sourced.contains(n)||semantic_numbers.contains(n));
    let head=format!("答案核对：讲解 {}，和{}不一致",before(&ours),said.join("；"));let name=ctx.cfg.values["verdict_model"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or_else(||ctx.cfg.values["answer_model"].as_str().unwrap_or("")).trim();
    ctx.activity(&format!("答案和{}不一致，正在核对",said.iter().map(|v|v.split(' ').next().unwrap_or("")).collect::<Vec<_>>().join("、")))?;
    let mut ballot_task=t.clone();if method{ballot_task["type"]=json!(review_kind(t))}ballot_task["semantic_numbers"]=json!(semantic_numbers.iter().filter(|n|!truthy(&disputed[n.as_str()]["picture"])).filter_map(|n|n.parse::<i64>().ok()).collect::<Vec<_>>());
    // A second opinion, from the photo or from the local text review, changes the
    // answer only when every vote of the judge agrees (AA-183, AA-193). One vote
    // against the change therefore ends a local dispute.
    let pictured=|n:&str|semantic_numbers.contains(n)&&truthy(&disputed[n]["picture"]);
    let twice=|n:&str|pictured(n)&&truthy(&disputed[n]["direct"]);
    // Nothing is left for the judge when the page itself has answered.
    let settled=!keyed&&corrected.iter().all(|n|firm.contains(n)&&!key_backed.contains(n))&&semantic_numbers.iter().all(|n|twice(n));
    // The judge is asked only what the page has not already answered.
    let mut asked=ours.clone();asked.as_object_mut().unwrap().retain(|n,_|!twice(n)&&!(firm.contains(n)&&!key_backed.contains(n)));
    // These change only when every vote backs the other answer, so one vote against ends the count.
    // An opinion the matched original key shares is no longer alone: the key's majority is enough.
    let shared=|n:&String|unsure.contains(n)&&checks.iter().any(|(img,c)|img.is_none_or(|i|!differing.contains(&(i,n.clone())))&&list(&c["wrong"]).iter().any(|p|p[0].to_string()==*n&&answer_same(array_s(p,2),s(&red,n))));
    let strict=|n:&String|unsure.contains(n)&&!shared(n)||semantic_numbers.contains(n)&&!pictured(n);
    let other=|n:&String|if unsure.contains(n){&red[n.as_str()]}else{&disputed[n.as_str()]["letter"]};
    let any_picture=semantic_numbers.iter().any(|n|pictured(n)&&!twice(n));
    let evidence=json!(evidence);let votes=if settled||asked.as_object().is_none_or(|m|m.is_empty()){0}else{3};let mut ballots:Vec<Value>=vec![];let mut errors=vec![];let mut all=vec![];
    let upheld=|ballots:&[Value],n:&str|ballots.iter().filter(|b|alike(&b[n][0],&ours[n],grammar)).count()>=2;
    // A vote thrown out for its form is no vote against: one is cast again (tickets 744, 844).
    // So is one that lost a question which needs every vote; what it did say is kept.
    let mut again=1;let mut i=0;let mut held=json!({});
    while i<votes{if i>0&&number_keys(&asked).iter().all(|n|strict(n)&&all.iter().any(|b:&Value|!alike(&b[n.as_str()][0],other(n),grammar))){break}if i==2&&if any_picture{number_keys(&asked).iter().all(|n|pictured(n)&&upheld(&ballots,n))}else{!number_keys(&asked).iter().any(|n|strict(n))&&settled_by_two(&all[0],&all[1],&asked)}{break}match model.verdict(q,&ballot_task,&asked,&evidence,&analysis,name){Ok(mut v)=>{
        if let Some(m) = v.as_object_mut() {
            let dropped = m.shift_remove("_dropped");
            errors.extend(dropped.iter().flat_map(list).filter_map(Value::as_str).map(str::to_owned));
            m.retain(|n, row| ours.get(n).is_some() && !array_s(row, 0).is_empty());
            // A vote for our answer is never lost to the one before it.
            for (n, row) in held.as_object().unwrap() {
                if !(strict(n) && m.get(n).is_some_and(|new| alike(&new[0], &ours[n.as_str()], grammar))) { m.insert(n.clone(), row.clone()); }
            }
            let lacks = dropped.is_some() && number_keys(&asked).iter().any(|n| strict(n) && m.get(n).is_none());
            if again>0 && (m.is_empty() || lacks) { again-=1; held=v; continue }
            held=json!({});
            if !m.is_empty() { ballots.push(v.clone()); }
        }
        all.push(v)
    },Err(e)=>{errors.push(e);if truthy(&held){ballots.push(held.clone());all.push(held);held=json!({});}else{all.push(Value::Null);}}}i+=1;}
    let mut verdict=json!({});let mut tally=vec![];
    for n in number_keys(&ours){let answers:Vec<_>=ballots.iter().filter_map(|v|v.get(&n)).collect();let mut best=None;let mut count=0;
        for p in &answers{let similarity=answers.iter().filter(|v|answer_same(array_s(p,0),array_s(v,0))).count();if similarity>count{best=Some(*p);count=similarity}}
        // One vote for the answer settles a local dispute, so count the ballots cast.
        let quorum=if semantic_only||strict(&n){ballots.len()}else{votes};
        if twice(&n){verdict[&n]=json!([disputed[&n]["letter"],disputed[&n]["reason"],disputed[&n]["quote"]]);}
        else if pictured(&n){
            if let Some(v)=best&&count==votes&&alike(&v[0],&disputed[&n]["letter"],grammar)&&!array_s(v,1).trim().is_empty(){verdict[&n]=v.clone();}
            else if upheld(&ballots,&n){verdict[&n]=ballots.iter().find(|b|alike(&b[&n][0],&ours[&n],grammar)).unwrap()[&n].clone();t["_picture_upheld"][&n]=json!(true);}
        }else if let Some(v)=best&&count*2>quorum&&(!unsure.contains(&n)||shared(&n)||count==votes||alike(&v[0],&ours[&n],grammar))&&(!semantic_numbers.contains(&n)||!array_s(v,1).trim().is_empty()&&(v[0]==ours[&n]||count==votes&&v[0]==disputed[&n]["letter"]&&!supporting_quote(&t["_semantic_items"][&n],array_s(v,2)).is_empty())){verdict[&n]=v.clone();}
        tally.push(format!("第{n}题 {}",answers.iter().map(|v|array_s(v,0)).collect::<Vec<_>>().join("/")));
    }
    let tally=tally.join("；");
    let ruled=format!("{}；投票 {tally}",number_keys(&verdict).iter().map(|n|format!("第{n}题 {}（{}）",array_s(&verdict[n],0),array_s(&verdict[n],1))).collect::<Vec<_>>().join("，"));
    for n in corrected.iter().filter(|n| !unsure.contains(*n)) {
        if !grammar && let Some(winner) = verdict.get(n) {
            let vote = ballots.iter().rev().map(|v| &v[n])
                .filter(|v| v[0] == winner[0] && student_reason(v).is_some())
                .max_by_key(|v| !array_s(v, 2).is_empty());
            t["_paper_conflicts"][n]["vote"] = vote.cloned().unwrap_or_else(|| json!([winner[0], ""]));
        }
    }
    let mut paper = Vec::new();
    let mut decision = if truthy(&verdict) {
        if votes==0{format!("两次看原图一致，未送判决：{ruled}")}else{format!("{name} 判定 {ruled}")}
    } else if votes == 0 {
        "卷面订正两次读到同一个字母，未送判决".to_owned()
    } else if ballots.is_empty() {
        errors.sort();
        errors.dedup();
        let reason = if errors.is_empty() { "回复里没有判定".into() } else { errors.join("；") };
        format!("复核没给出判定（{reason}）")
    } else {
        format!("{name} 复核 {} 票意见不一（{tally}）", ballots.len())
    };
    let choices = match review_kind(t) {
        "阅读理解" | "完形填空" => "ABCD",
        "七选五" => "ABCDEFG",
        _ => "",
    };
    for n in &corrected {
        let mark = s(&red, n);
        if !choices.contains(mark) || unsure.contains(n) { continue; }
        // A matched key on our side is the one thing that outranks the paper.
        if firm.contains(n) && !key_backed.contains(n) {
            if let Some(votes) = verdict.as_object_mut() { votes.shift_remove(n); }
            decision.push_str(&format!("；第{n}题两次看原图都读到订正 {mark}，按卷面订正重写讲解"));
            paper.push(n);
            continue;
        }
        if key_questions.contains(n) || verdict.get(n).is_some() { continue; }
        let cause = if ballots.iter().any(|v| v.get(n).is_some()) { "意见不一" } else { "复核没给出判定" };
        decision.push_str(&format!("；第{n}题{cause}，按卷面红笔订正 {mark} 重写讲解"));
        paper.push(n);
    }
    if paper.is_empty() {
        if !truthy(&verdict) { ctx.event("WARN",&format!("{head}；{decision}，按原来的发出"))?;return Ok(None) }
        if number_keys(&verdict).iter().all(|n|answer_fits(s(&ours,n),array_s(&verdict[n],0),grammar)){let settled=number_keys(&ours).iter().all(|n|truthy(&t["_picture_upheld"][n]));ctx.event(if settled{"INFO"}else{"WARN"},&format!("{head}；{name} 复核维持原答案：{ruled}"))?;return Ok(None)}
    }
    let mut fixed=json!({});for(n,a)in original.as_object().unwrap(){fixed[n]=verdict.get(n).cloned().unwrap_or_else(||json!([a,""]));}
    for &n in &paper { fixed[n] = json!([red[n], "按卷面手写订正，结合原文讲清理由。"]); }
    if (!semantic_numbers.is_empty()||!unsure.is_empty())&&t["type"]=="七选五"{let mut counts=HashMap::<String,usize>::new();let mut initial=HashMap::<String,usize>::new();for(n,a)in original.as_object().unwrap(){*counts.entry(array_s(&fixed[n],0).into()).or_default()+=1;*initial.entry(a.as_str().unwrap_or("").into()).or_default()+=1;}if counts.iter().any(|(k,v)|*v>initial.get(k).copied().unwrap_or(0).max(1)){t["_verdict_issue"]=json!("复核改判会把同一选项填入两个空，保留原稿待核对");ctx.event("WARN",&format!("{head}；{}",s(t,"_verdict_issue")))?;return Ok(None)}}
    let basis = if paper.is_empty() { "判定" } else { "要求" };
    let mut after=json!({});
    for attempt in 1..=2 {
        let mut revised = t.clone();
        revised["fixed_answers"] = fixed.clone();
        let again = match model.answer(q, &mut revised, ctx.index, ctx.total) {
            Ok(text) => text,
            Err(e) if !paper.is_empty() && attempt == 1 => {
                ctx.event("WARN",&format!("{head}；{decision}，首次重写失败（{e}），再试一次"))?;
                continue;
            }
            Err(e) => {
                ctx.event("WARN",&format!("{head}；{decision}，第{attempt}次重写失败（{e}），按原来的发出"))?;
                return Ok(None);
            }
        };
        let text=crate::segments::split_unclear(&again).0;after=summary_answers(crate::segments::split_summary(&text).1,grammar);
        if number_keys(&fixed).iter().all(|n|answer_fits(s(&after,n),array_s(&fixed[n],0),grammar)){
            if let Some(conflicts) = t.get_mut("_paper_conflicts").and_then(Value::as_object_mut) {
                for n in &paper { conflicts.shift_remove(n.as_str()); }
            }
            ctx.event("WARN",&format!("{head}；{decision}，已按{basis}重写讲解"))?;return Ok(Some(again))}
    }
    let issue = if paper.is_empty() { "重写未落实复核判定" } else { "重写未落实卷面订正要求" };
    t["_verdict_issue"]=json!(format!("{issue}：{}",number_keys(&fixed).iter().map(|n|format!("第{n}题 {}",array_s(&fixed[n],0))).collect::<Vec<_>>().join("，")));
    ctx.event("WARN",&format!("{head}；{decision}，重写两次仍没按{basis}讲：{}，保留原讲解待核对",before(&after)))?;Ok(None)
}

