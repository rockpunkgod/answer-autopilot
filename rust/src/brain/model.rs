//! Production dispatch for the same model requests prepared and captured during shadow runs.
use super::*;
use crate::{answer_flow::{Models,evidence},config::{spelling,truthy},model_prompts::{AnswerPrompts,PlanningOrder},planning::classifier::Planner,service::probes};
use answer_vision::{choice_visual::{self,FigureConfig,Pages},detector::PageOcr,grade_read::Ask,photos::PhotoResult,writing::content};
pub struct Teacher<'a,T:Transport>{
    pub st:&'a Settings,
    pub ocr:&'a mut PageOcr,
    pub prompts:&'a mut AnswerPrompts,
    pub order:&'a PlanningOrder,
    pub verified:&'a Value,
    pub cloze:&'a Value,
    pub transport:&'a mut T,
    pub figure_reader:Option<&'a Ask<'a>>,
    pub log:&'a Log,
    /// Conclusion marks taken out of every draft of the current task.
    pub concluded:Vec<super::conclusions::Conclusion>,
    /// The first draft of a task. Every rewrite after a check is not one.
    pub drafting:bool,
}
pub fn u2_reader<'a>(st:&'a Settings,usage:crate::usage::Usage,purpose:&'a str)->impl Fn(&Value,Option<&str>,Option<Duration>,u32)->PhotoResult<String> + Sync + 'a{
    move |m,effort,timeout,n|{
        let caller=if purpose=="_ask_grade"{answer_vision::cloze_table::reading::request_purpose(m).unwrap_or(purpose)}else{purpose};
        if probes::reads_with_deepseek(st){return Ok(probes::deepseek_look(st,&usage,items(m),timeout,effort,n,caller)?)}
        let answer=probes::u2_chat(st,items(m),timeout,effort,n)?;
        usage.record("u2",caller,super::s(&st.values["u2_model"]),&Default::default());
        Ok(answer)
    }
}
pub fn figure_config(s:&Settings)->FigureConfig{FigureConfig{data_dir:s.home.clone(),u2_model:probes::reader_model(s).into(),u2_enabled:truthy(&s.values["u2_enabled"]),u2_timeout:Duration::from_secs_f64(s.values["u2_timeout_seconds"].as_f64().unwrap_or(300.).max(1.))}}
pub fn pages(v:&Value)->Pages{v.as_object().into_iter().flatten().filter_map(|(k,v)|Some((k.parse().ok()?,items(v).iter().filter_map(|v|v.as_u64().and_then(|n|n.try_into().ok())).collect()))).collect()}
pub fn pages_value(pages:&Pages)->Value{let mut out=json!({});for(n,qs)in pages{out[n.to_string()]=json!(qs);}out}
// One vote once thought for 35,000 tokens. The longest in three weeks of use was 11,260.
const VERDICT_LIMIT:u64=16_000;
fn ask_answer(tx:&mut impl Transport,model:&str,messages:&[Value],limit:Option<u64>,effort:Option<&str>)->Result<String,String>{
    tx.complete(Request{model,json:false,timeout:600,attempts:4,max_tokens:limit,purpose:"answer",effort},messages)
}
impl<T:Transport> Teacher<'_,T>{
    /// Solve the given questions from the original pages without any earlier answer.
    pub fn blind(&mut self,q:&Value,t:&Value,numbers:&BTreeSet<u32>)->Result<Value,String>{
        let kind=s(&t["type"]);
        let pages:Pages=items(&t["images"]).iter().filter_map(Value::as_i64).map(|n|(n,numbers.iter().copied().collect())).collect();
        if pages.is_empty(){return Err("没有题面原图".into())}
        let text=blind::request(t,numbers);
        let Some(content)=choice_visual::page_content(self.ocr,q,&pages,&text,kind,Some(&Pages::new())).map_err(|e|e.to_string())? else{return Err("题面原图未能读取".into())};
        // The model whose image support was probed, not one that may drop pictures.
        let model=probes::vision_model(self.st);
        let reply=self.transport.complete(Request{model,json:true,timeout:300,attempts:2,max_tokens:None,purpose:"blind_review",effort:None},&blind::messages(content))?;
        Ok(blind::parse(&reply,kind,numbers))
    }
}
impl<T:Transport> Teacher<'_,T>{
    /// Read the handwritten letters beside these questions. Nothing is solved.
    pub fn marks(&mut self,q:&Value,t:&Value,numbers:&BTreeSet<u32>)->Result<String,String>{
        let pages:Pages=items(&t["images"]).iter().filter_map(Value::as_i64).map(|n|(n,numbers.iter().copied().collect())).collect();
        let Some(content)=choice_visual::page_content(self.ocr,q,&pages,"","批改",None).map_err(|e|e.to_string())? else{return Err("题面原图未能读取".into())};
        let model=probes::vision_model(self.st);
        self.transport.complete(Request{model,json:true,timeout:300,attempts:2,max_tokens:None,purpose:"red_marks",effort:None},&marks::messages(numbers,t,content))
    }
    /// Solve one question from its print, without the draft or anything the student wrote.
    pub fn fresh(&mut self,t:&Value,number:u32)->Result<String,String>{
        let item=&t["_semantic_items"][number.to_string()];
        if s(&item["passage"]).is_empty()||item["options"].as_object().is_none_or(|o|o.len()<2){return Err("这题的印刷题面不全".into())}
        let print=evidence::source_text(&json!({number.to_string():marks::unwritten(item)}));
        let model=s(&self.st.values["answer_model"]);
        self.transport.complete(Request{model,json:true,timeout:300,attempts:2,max_tokens:None,purpose:"fresh_answer",effort:None},&marks::fresh_messages(number,&print))
    }
    /// The same beside one question, on the lines around it with the pens told apart by colour.
    pub fn pens(&mut self,q:&Value,t:&Value,number:u32)->Result<String,String>{
        let mut found=vec![];
        for page in super::turns::selected(q,t){
            let path=std::path::Path::new(s(&page["image_path"]));
            // On two photos the number may belong to two passages.
            if path.is_file()&&let Some(lines)=answer_vision::pens::question_lines(self.ocr,path,number).map_err(|e|e.to_string())?{found.push(lines);}
        }
        let [lines]=found.as_slice() else{return Err("题号所在的几行没有裁出来".into())};
        let picture=answer_vision::photo_url::image_part(lines,2200).map_err(|e|e.to_string())?;
        let model=probes::vision_model(self.st);
        self.transport.complete(Request{model,json:true,timeout:300,attempts:2,max_tokens:None,purpose:"pen_marks",effort:None},&marks::pen_messages(number,picture))
    }
}
impl<T:Transport> Models for Teacher<'_,T>{
    fn answer(&mut self,q:&Value,t:&mut Value,index:usize,total:usize)->Result<String,String>{
        let k=s(&t["type"]).to_owned();let spec=self.st;
        let teacher=s(&spec.values["answer_model"]);let writing=s(&spec.values["writing_vision_model"]).trim();let vision_model=if writing.is_empty(){teacher}else{writing};
        let mut messages=conversation::conversation(self.ocr,spec,self.prompts,q,t,index,total)?;
        let last=messages.len()-1;
        // Compared on questions with one definite answer only; essays and rewrites think in full.
        let effort=super::draft_effort(&spec.values,self.drafting,&k);
        let text=if truthy(&t["unit"]){
            if !conversation::official(spec){return Err("作文原图服务地址不符".into())}
            match ask_answer(self.transport,vision_model,&messages,Some(24000),None){
                Err(e) if e=="HTTP_400"&&spec.values["writing_image_side"].as_u64().unwrap_or(0)>1600=>{
                    messages[last]["content"]=content::unit_content(self.ocr,q,t,&content::unit_instructions(t,index,total),1600,&conversation::references(q,t)).map_err(|e|e.to_string())?;
                    ask_answer(self.transport,vision_model,&messages,Some(24000),None)?
                },out=>out?
            }
        }else if crate::planning::is_writing(&k)&&messages[last]["content"].is_array(){
            match ask_answer(self.transport,vision_model,&messages,Some(24000),None){
                Err(e) if matches!(e.as_str(),"HTTP_400"|"HTTP_413"|"HTTP_422")=>{
                    self.log.write("WARNING","autopilot",&format!("作文批改服务未接受本次原图，保留整份识别文字及来源限制（{e}）"));
                    let plain=format!("{}{}",s(&messages[last]["content"][0]["text"]),s(&SCOPE["TEXT_ONLY_ORIGIN"]));messages[last]["content"]=plain.into();
                    ask_answer(self.transport,teacher,&messages,None,None)?
                },out=>out?
            }
        }else if truthy(&t["_choice_pages"]){
            let images=pages(&t["_choice_pages"]);let figures=pages(&t["_reading_figures"]);
            let content=match choice_visual::page_content(self.ocr,q,&images,s(&messages[last]["content"]),&k,(!figures.is_empty()).then_some(&figures)){
                Ok(v)=>v,Err(e)=>{self.log.write("WARNING","autopilot",&format!("无法读取本题配图原页：{e}"));None}
            };
            let original=if let Some(image)=content{
                messages[last]["content"]=image;
                match ask_answer(self.transport,teacher,&messages,None,effort){Ok(v)=>Some(v),Err(e) if matches!(e.as_str(),"HTTP_400"|"HTTP_413"|"HTTP_422")=>None,Err(e)=>return Err(e)}
            }else{None};
            if let Some(value)=original{value}else{
                t.as_object_mut().unwrap().shift_remove("_choice_pages");t["_choice_image_fallback"]=true.into();
                let numbers=crate::intake_text::question_numbers(s(&t["targets"])).map_err(|e|e.to_string())?;
                t["_choice_visual"]=choice_visual::notes(self.ocr,q,t,&numbers,&figure_config(spec),self.figure_reader,|why|self.log.write("WARNING","autopilot",why),None).into();
                let retry=conversation::conversation(self.ocr,spec,self.prompts,q,t,index,total)?;ask_answer(self.transport,teacher,&retry,None,effort)?
            }
        }else{ask_answer(self.transport,teacher,&messages,None,effort)?};
        let text=if super::conclusions::wanted(&k){let (text,marks)=super::conclusions::take(&text);let text=super::conclusions::closing(text,&marks);self.concluded.extend(marks);text}else{text};
        let cleaned=clean_answer(&k,&text);
        Ok(if let Some(pair)=super::spelling::pair(q,t) { pair.correct(&cleaned) } else { cleaned })
    }
    fn verdict(&mut self,q:&Value,t:&Value,ours:&Value,lines:&Value,analysis:&str,model:&str)->Result<Value,String>{
        let ours=ours.as_object().into_iter().flatten().filter_map(|(n,v)|n.parse().ok().map(|num|(num,spelling(v)))).collect::<BTreeMap<_,_>>();
        let lines=items(lines).iter().map(|v|s(v).to_owned()).collect::<Vec<_>>();
        let system=self.prompts.answer_system(s(&t["type"]),s(&self.st.values["answer_spec"])).map_err(|e|e.to_string())?;
        let (messages,quoted)=verdict::messages(&system,q,t,&ours,&lines,analysis,&evidence::source_text(&t["_semantic_items"]),&marking::blank_map(q,t,s(&t["type"])));
        let raw=self.transport.complete(Request{model,json:false,timeout:600,attempts:4,max_tokens:Some(VERDICT_LIMIT),purpose:"verdict",effort:None},&messages)?;
        Ok(verdict::parse(&raw,t,&ours,&quoted,evidence::supporting_quote))
    }
    fn classify(&mut self,q:&Value)->Result<Value,String>{
        let model=s(&self.st.values["classify_model"]);let tx=&mut self.transport;
        Planner{order:self.order,verified:self.verified,cloze:self.cloze,ocr:self.ocr}.classify(q,|messages,timeout,purpose|{
            tx.complete(Request{model,json:true,timeout,attempts:4,max_tokens:None,purpose:purpose.unwrap_or("classify"),effort:None},messages)
        })
    }
    fn resend_request(&mut self,student:&str,where_:&str,fixed:&str)->Result<String,String>{super::resend_request(s(&self.st.values["classify_model"]),self.transport,student,where_,fixed)}
    fn human_sentence(&mut self,sentence:&str)->Result<String,String>{super::human_sentence(s(&self.st.values["classify_model"]),self.transport,sentence)}
}
