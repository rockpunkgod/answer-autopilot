//! Project the question only from tidInfo.question.content. Keep the checking keys in separate fields.
use super::journal::sha;
use html5ever::tokenizer::{BufferQueue,Token,TokenSink,TokenSinkResult,Tokenizer,StartTag,EndTag};
use regex::Regex;
use serde_json::{json,Value};
use std::{cell::{Cell,RefCell},collections::HashSet,sync::LazyLock};

static NUMBER:LazyLock<Regex>=LazyLock::new(||Regex::new(r"(?m)^\s*(?:\((\d{1,3})\)|（(\d{1,3})）|(\d{1,3})[.、．)])\s*").unwrap());
static OPTION:LazyLock<Regex>=LazyLock::new(||Regex::new(r"([A-G])[.、．:：)]\s*").unwrap());
static BLANK:LazyLock<Regex>=LazyLock::new(||Regex::new(r"_{2,}").unwrap());
static TAG:LazyLock<Regex>=LazyLock::new(||Regex::new(r"<[^>]+>").unwrap());
pub(super) static ANY_TAG:LazyLock<Regex>=LazyLock::new(||Regex::new(r"<[^>]*>").unwrap());
static SPACE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[ \t]+").unwrap());
#[derive(Default)]
struct Html{parts:RefCell<String>,ignored:Cell<usize>,image:Cell<bool>}
impl TokenSink for Html{
    type Handle=();
    fn process_token(&self,token:Token,_:u64)->TokenSinkResult<()>{
        match token{
            Token::TagToken(t)=>{
                let name=t.name.as_ref();let ignore=matches!(name,"script"|"style");
                match t.kind{
                    StartTag=>{
                        if ignore{self.ignored.set(self.ignored.get()+1)}
                        if self.ignored.get()==0 {
                            match name{
                                "p"|"div"|"br"|"tr"|"li"=>self.parts.borrow_mut().push('\n'),
                                "td"|"th"=>self.parts.borrow_mut().push('\t'),
                                "img"=>self.image.set(true),
                                "span" if t.attrs.iter().any(|a|a.name.local.as_ref()=="class"&&a.value.split_whitespace().any(|s|s=="tkspec-fill-blank-underline"))=>self.parts.borrow_mut().push_str(" ____ "),
                                _=>{}
                            }
                        }
                        if t.self_closing {
                            if ignore{self.ignored.set(self.ignored.get().saturating_sub(1))}
                            if self.ignored.get()==0 && matches!(name,"p"|"div"|"tr"|"li"){self.parts.borrow_mut().push('\n')}
                        }
                    }
                    EndTag=>{if ignore{self.ignored.set(self.ignored.get().saturating_sub(1))}
                        if self.ignored.get()==0&&matches!(name,"p"|"div"|"tr"|"li"){self.parts.borrow_mut().push('\n')}}
                }
            }
            Token::CharacterTokens(s) if self.ignored.get()==0=>self.parts.borrow_mut().push_str(&s),
            _=>{}
        }
        TokenSinkResult::Continue
    }
}
pub(crate) fn parse_html(raw:&str)->(String,bool){
    let input=BufferQueue::default();input.push_back(raw.into());
    let tokenizer=Tokenizer::new(Html::default(),Default::default());let _=tokenizer.feed(&input);tokenizer.end();
    let sink=tokenizer.sink;
    let out=sink.parts.into_inner().split(['\n','\r','\u{b}','\u{c}','\u{1c}','\u{1d}','\u{1e}','\u{85}','\u{2028}','\u{2029}']).filter(|s|!s.trim().is_empty()).map(|l|l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n");
    (out,sink.image.get())
}
struct Label<'a>{letter:&'a str,start:usize,end:usize}
fn labels(text:&str)->Vec<Label<'_>>{
    OPTION.captures_iter(text).filter_map(|c|{
        let m=c.get(0)?;let letter=c.get(1)?.as_str();
        if m.start()>0&&!text[..m.start()].chars().next_back()?.is_whitespace(){return None}
        Some(Label{letter,start:m.start(),end:m.end()})
    }).collect()
}
fn options(text:&str,labels:&[Label],start:usize,len:usize)->Value{
    let mut obj=json!({});for (i,label) in labels.iter().enumerate().skip(start).take(len){
        let end=labels.get(i+1).map_or(text.len(),|l|l.start);
        obj[label.letter]=json!(text[label.end..end].trim());
    }obj
}
pub fn structure(text:&str)->Value{
    let starts:Vec<_>=NUMBER.captures_iter(text).collect();let mut questions=Vec::new();let mut missing=Vec::<String>::new();
    for (i,m) in starts.iter().enumerate(){
        let number=(1..=3).find_map(|n|m.get(n)).unwrap().as_str();
        let end=starts.get(i+1).map_or(text.len(),|c|c.get(0).unwrap().start());
        let block=text[m.get(0).unwrap().end()..end].trim();let labels=labels(block);let order:Vec<_>=labels.iter().map(|l|l.letter).collect();
        if !matches!(order.join("").as_str(),"ABCD"|"ABCDEFG"){missing.push(format!("question:{number}:complete_options"));continue}
        let opts=options(block,&labels,0,labels.len());if opts.as_object().unwrap().values().any(|x|x==""){missing.push(format!("question:{number}:nonempty_options"));continue}
        questions.push(json!({"number":number,"source_ordinal":i+1,"stem":block[..labels[0].start].trim(),"options":opts,"option_order":order}));
    }
    let mut passage=starts.first().map_or(text,|m|text[..m.get(0).unwrap().start()].trim());
    if starts.is_empty(){
        let labels=labels(text);
        if !labels.is_empty() && labels.len()%4==0 && labels.iter().enumerate().all(|(i,l)|l.letter==["A","B","C","D"][i%4]){
            passage=text[..labels[0].start].trim();
            for offset in (0..labels.len()).step_by(4){
                let opts=options(text,&labels,offset,4);
                if opts.as_object().unwrap().values().all(|x|x!=""){questions.push(json!({"number":null,"source_ordinal":offset/4+1,"stem":"","options":opts,"option_order":["A","B","C","D"]}))}
            }
            missing.push("printed_question_numbers".into());
        }
    }
    if questions.is_empty(){missing.push("numbered_questions".into())}
    if passage.is_empty(){missing.push("reading_material".into())}
    let mut seen=HashSet::new();
    if questions.iter().filter_map(|q|q["number"].as_str()).any(|n|!seen.insert(n)){missing.push("unique_printed_numbers".into())}
    let blanks=BLANK.find_iter(passage).count();
    if !questions.is_empty()&&questions.iter().all(|q|q["stem"]=="")&&blanks!=questions.len(){missing.push("all_cloze_blank_contexts".into())}
    json!({"passage":passage,"questions":questions,"missing_fields":missing,"text_structure_complete":missing.is_empty(),"blank_count":blanks})
}
struct Found{candidates:Vec<Value>,keys:Value,analyses:Value,seen:HashSet<String>}
impl Found{
    fn walk(&mut self,node:&Value,path:&str,depth:usize){
        if depth>6||self.candidates.len()>=2{return}
        if let Some(arr)=node.as_array(){
            for(i,x)in arr.iter().enumerate().take(30){self.walk(x,&format!("{path}[{i}]"),depth+1)}
        }else if node.is_object(){
            for field in ["tidInfo","tidInfoDx"]{
                let info=&node[field];
                let q=&info["question"];let Some(raw)=q["content"].as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=200000)else{continue};
                let (text,image)=parse_html(raw);if !(8..=40000).contains(&text.chars().count()){continue}
                let digest=sha(&text);if !self.seen.insert(digest.clone()){continue}
                let id=format!("zyb-text:{digest}");let mut item=structure(&text);
                if image||crate::config::truthy(&q["picList"]){item["missing_fields"].as_array_mut().unwrap().push(json!("reference_image_content_unverified"));item["text_structure_complete"]=json!(false)}
                item["hint_id"]=json!(id);item["source_path"]=json!(format!("{path}.{field}.question.content"));item["text"]=json!(text);item["text_sha256"]=json!(digest);
                self.candidates.push(item);
                let analysis=&info["analysis"];
                let branches=["dynAnalysis","aiAnalysis"];
                let key=branches.iter().find_map(|b|analysis[*b]["answer"].as_str().map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned)).unwrap_or_else(||{
                    let input=info["answer"].as_array().into_iter().flatten().filter_map(|a|a["content"].as_str()).collect::<Vec<_>>().join(" ");parse_html(&input).0.trim().to_owned()
                });
                if !key.is_empty(){self.keys[&id]=json!(key.chars().take(4000).collect::<String>())}
                if let Some(an)=branches.iter().find_map(|b|analysis[*b]["analyze"].as_str().filter(|s|!s.trim().is_empty())){
                    let body=TAG.replace_all(an," ");self.analyses[&id]=json!(SPACE.replace_all(&body," ").trim().chars().take(6000).collect::<String>());
                }
                if self.candidates.len()>=2{break}
            }
        }
    }
}
const QUESTION:&[&str]=&["question","questiontext","questioncontent","questioninfo","questionhtml","questiondesc","problem","stem","title","titlecontent","passage","material","article","options","optionlist","choices","option","choice","questionlist"];
const LEAF:&[&str]=&["text","html","value","content","body","label","description"];
const SKIP:&[&str]=&["answer","analysis","solution","explain","explanation","correct","knowledge","solve","reason","hint","score"];
const BRANCH_SKIP:&[&str]=&["queryinfo","vipinfo","vipvideo","svipvideo","aiinfo","aiwriting","autoinfo","adinfo","ads","advertisement","advertisements","banner","banners","promotion","promotions","videoinfo","videowindow","explainlabel","updateinfo","upgradeinfo"];
fn fallback(out:&mut Vec<String>,node:&Value,inside:bool,depth:usize){
    if depth>12||out.len()>=6{return}
    if let Some(arr)=node.as_array(){for el in arr.iter().take(30){fallback(out,el,inside,depth+1)}}
    if let Some(obj)=node.as_object(){
        for(k,v)in obj.iter().take(80){
            let name=k.to_ascii_lowercase().chars().filter(char::is_ascii_alphanumeric).collect::<String>();
            if BRANCH_SKIP.contains(&name.as_str())||SKIP.iter().any(|s|name.contains(s)){continue}
            let field=QUESTION.contains(&name.as_str())&&(inside||!matches!(name.as_str(),"title"|"titlecontent"));
            if let Some(s)=v.as_str().filter(|_|field||(inside&&(QUESTION.contains(&name.as_str())||LEAF.contains(&name.as_str())))){
                let stripped=ANY_TAG.replace_all(s," ");
                let clean=parse_html(&stripped).0.chars().map(|c|if c<' '{' '}else{c}).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
                if out.len()<6 && (8..=1600).contains(&clean.chars().count()) && !out.iter().any(|x|x.to_lowercase()==clean.to_lowercase()){out.push(clean)}
            }else if v.is_object()||v.is_array(){fallback(out,v,inside||field,depth+1)}
        }
    }
}
pub fn extract(decoded:&Value)->(Vec<Value>,Vec<String>,Value,Value){
    let mut found=Found{candidates:Vec::new(),keys:json!({}),analyses:json!({}),seen:HashSet::new()};
    let pages=&decoded["mainPageInfo"];if pages.is_array(){found.walk(pages,"decoded.mainPageInfo",0)}
    let mut hints:Vec<_>=found.candidates.iter().map(|c|c["text"].as_str().unwrap_or("").chars().take(1600).collect::<String>()).collect();
    if hints.is_empty(){fallback(&mut hints,pages,false,0)}
    (found.candidates,hints,found.keys,found.analyses)
}
