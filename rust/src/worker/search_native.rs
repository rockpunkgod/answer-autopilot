//! Printed-keyword lookup and the durable budget shared by all pages of an order.
use crate::cursor::fingerprint::text_key;
use answer_vision::writing::spaced_json;
use regex::Regex;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    sync::{LazyLock, Mutex, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod journal;
pub mod provider;
pub mod lookup;
pub mod matching;
pub mod bank;
pub mod enrich;
mod trust;

static SCHOOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([\u4e00-\u9fff]{2,16}(?:协作体|联合体|联盟|中学|附中|联考))").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+(?:['’][A-Za-z]+)?").unwrap());
static RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:[A-Za-z]+[ \t]+){5,}[A-Za-z]+").unwrap());
static PRIVATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)姓名|班级|考号|学号|手机号|(?:name|class|school|student\s+id)\s*[:：]").unwrap());
static STUDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new("同学|老师|学生").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(英语|英語).{0,6}(试题|试卷|考试)").unwrap());
static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"20\d{2}|高[一二三]|期[中末]|月考|[一二三]模").unwrap());
static LINKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https://[!-~]+").unwrap());
static STOP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| "according answer answers article appropriate author based below best blank blanks bracket brackets choose choices complete completion correct correctly directions each exercise following given grammar incorrect instructions letter letters numbered numbers options passage passages paragraph paragraphs parentheses question questions read reading response select sentence sentences sheet spaces statement statements suitable suggested table text understanding underlined which words writing written after before could first should their there these those would where".split_whitespace().collect());

pub fn keywords(raw: &str, second: &str) -> (String, Vec<String>, String, String) {
    let header = raw.lines().take(3).find(|s| s.chars().count() <= 80 && !PRIVATE.is_match(s)
        && !STUDENT.is_match(s) && HEADING.is_match(s) && SCHOOL.is_match(s)).unwrap_or("").trim();
    let school = SCHOOL.find(header).map(|m| m.as_str()).unwrap_or("");
    let tags: Vec<String> = TAGS.find_iter(header).map(|m| m.as_str().to_owned()).collect();
    let other = format!(" {} ", WORD.find_iter(second).map(|m| m.as_str().to_ascii_lowercase()).collect::<Vec<_>>().join(" "));
    let mut best = String::new();
    let mut best_score = (0,0);
    if !second.is_empty() {
        for line in raw.lines().filter(|s| !PRIVATE.is_match(s)) {
            for run in RUN.find_iter(line) {
                let words: Vec<_> = WORD.find_iter(run.as_str()).map(|m|m.as_str()).collect();
                for start in (0..words.len().saturating_sub(5)).step_by(4) {
                    let span = &words[start..words.len().min(start+8)];
                    let distinctive: HashSet<_> = span.iter().map(|s| s.to_ascii_lowercase()).filter(|w| w.len()>=5 && !STOP.contains(w.as_str())).collect();
                    let phrase = span.join(" ");
                    let score = (distinctive.iter().map(String::len).sum(),phrase.len());
                    if distinctive.len()>=2 && score>best_score && other.contains(&format!(" {} ",phrase.to_ascii_lowercase())) {
                        best=phrase;best_score=score;
                    }
                }
            }
        }
    }
    let other_heading = text_key(&second.lines().take(4).collect::<Vec<_>>().join("\n"));
    let title = if !school.is_empty() && !tags.is_empty() && other_heading.contains(school) && tags.iter().all(|tag|other_heading.contains(tag)) {
        format!("{} {} 英语",school,tags.join(" "))
    } else {String::new()};
    (school.into(), tags, title, best)
}
pub fn search_query(title: &str, phrase: &str, school: &str) -> String {
    if phrase.is_empty() {return title.into()}
    let mut parts=Vec::new();
    if !title.is_empty() && !school.is_empty() {parts.push(school.to_owned())}
    parts.push(format!("\"{phrase}\""));parts.push("英语试题".into());
    parts.join(" ")
}
pub fn allowed(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else{return false};
    let host=u.host_str().unwrap_or("");
    let site=matches!(host,"www.wh111.com"|"m.wh111.com"|"wh111-store.oss-cn-shenzhen.aliyuncs.com"|"zy.21cnjy.com"|"www.21cnjy.com"|"www.51jiaoxi.com"|"www.gaokao.com");
    let pdf=u.path().to_ascii_lowercase().ends_with(".pdf") && matches!(host,"img.gaokaozhitongche.com"|"raw.githubusercontent.com");
    u.scheme()=="https" && u.username().is_empty() && u.password().unwrap_or("").is_empty() && u.port_or_known_default()==Some(443) && (site || pdf || (host=="www.chujuan.cn" && u.path()=="/question/search"))
}
pub fn candidate_links(parts:&[Value]) -> Vec<String> {
    let mut found=Vec::new();
    for p in parts.iter().filter(|p|p["kind"]=="text"){
        for m in LINKS.find_iter(p["text"].as_str().unwrap_or("")) {
            let url=m.as_str().trim_end_matches(&['.',',',';',':','!','?',')',']','}'][..]);
            if allowed(url) && !found.iter().any(|u|u==url){found.push(url.to_owned());if found.len()==3{return found}}
        }
    }
    found
}
pub fn public_get(url:&str,deadline:Instant,limit:usize)->Result<Vec<u8>,String>{
    if !allowed(url) || Instant::now()>=deadline {return Err("source unavailable".into())}
    let timeout=deadline.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(100),Duration::from_secs(5));
    let client=Client::builder().timeout(timeout).redirect(Policy::custom(|a| {
        if a.previous().len()>=10 || !allowed(a.url().as_str()){a.error("unsupported source")}else{a.follow()}
    })).build().map_err(|e|e.to_string())?;
    let mut response=client.get(url).send().and_then(|r|r.error_for_status()).map_err(|e|e.without_url().to_string())?;
    let mut out=Vec::new();
    let mut chunk=[0;65536];
    while out.len()<=limit && Instant::now()<deadline {
        let cap=(limit+1-out.len()).min(chunk.len());
        let n=response.read(&mut chunk[..cap]).map_err(|e|e.to_string())?;
        if n==0{return Ok(out)}out.extend_from_slice(&chunk[..n]);
    }
    Err("source too large or timed out".into())
}
const FIELDS:[&str;7]=["id","question_id","kind","role","text","image_path","quote"];
pub fn keyword_budget_revision(question:&Value,wanted:&[i64])->String{
    let take=|p:&Value|Value::Array(FIELDS.iter().map(|f|p[*f].clone()).collect());
    let parts:Vec<_>=question["parts"].as_array().into_iter().flatten().map(take).collect();
    let relevant:Vec<_>=question["image_catalog"].as_array().into_iter().flatten().filter(|p|wanted.is_empty()||p["image_number"].as_i64().is_some_and(|n|wanted.contains(&n))).map(take).collect();
    let mut data=json!([parts,relevant]);data.sort_all_objects();
    format!("{:x}",Sha256::digest(spaced_json(&data)))
}
pub fn wall_now()->f64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()}
pub struct KeywordBudget{pub saved:Value,deadline:Option<Instant>}
impl KeywordBudget{
    pub fn restore(saved:&Value,now:Instant,wall:f64)->Self{
        let mut saved=if saved.is_object(){saved.clone()}else{json!({})};
        let deadline=saved["deadline"].as_f64().filter(|v|*v!=0.).map(|v|now+Duration::from_secs_f64((v-wall).max(0.)));
        if !saved["images"].is_object(){saved["images"]=json!({})}
        for image in saved["images"].as_object_mut().unwrap().values_mut(){
            if let Some(start)=image["started_at"].as_f64(){
                image["spent"]=json!((image["spent"].as_f64().unwrap_or(0.)+(wall-start).max(0.)).min(22.));
                image.as_object_mut().unwrap().shift_remove("started_at");
            }
        }
        Self{saved,deadline}
    }
    pub fn with_image<T>(&mut self,number:i64,clock:impl Fn()->(Instant,f64),mut save:impl FnMut(&Value)->Result<(),String>,action:impl FnOnce(Instant)->Result<T,String>)->Result<T,String>{
        let (now,wall)=clock();
        let global=*self.deadline.get_or_insert_with(||{self.saved["deadline"]=json!(wall+60.);now+Duration::from_secs(60)});
        let k=number.to_string();
        if !self.saved["images"][&k].is_object(){self.saved["images"][&k]=json!({"spent":0})}
        let spent=self.saved["images"][&k]["spent"].as_f64().unwrap_or(0.);
        let end=global.min(now+Duration::from_secs_f64((22.-spent).max(0.)));
        self.saved["images"][&k]["started_at"]=json!(wall);
        save(&self.saved)?;
        let result=action(end);
        let elapsed=clock().0.saturating_duration_since(now).as_secs_f64();
        self.saved["images"][&k]["spent"]=json!((spent+elapsed).min(22.));
        self.saved["images"][&k].as_object_mut().unwrap().shift_remove("started_at");
        save(&self.saved)?;
        result
    }
}
pub fn bounded<T:Send+'static>(deadline:Instant,action:impl FnOnce()->Result<T,String>+Send+'static)->Result<T,String>{
    const TIMED_OUT:&str="关键词补查时间预算已用完";
    if Instant::now()>=deadline{return Err(TIMED_OUT.into())}
    let(tx,rx)=mpsc::sync_channel(1);
    std::thread::Builder::new().name("keyword-lookup".into()).spawn(move ||{let _=tx.send(action());}).map_err(|e|e.to_string())?;
    let result=rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_|TIMED_OUT)?;
    if Instant::now()>=deadline{Err(TIMED_OUT.into())}else{result}
}
