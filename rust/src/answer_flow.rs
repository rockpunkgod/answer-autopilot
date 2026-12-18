//! Per-worksheet answer generation, independent checks and the frozen delivery handoff.
use serde_json::Value;
use std::collections::BTreeSet;
use crate::service::question_review::rx;
pub mod keys;
pub mod evidence;
pub mod cloze;
pub mod repairs;
mod red_words;
pub mod options;
pub mod followup;
pub mod gap_review;
pub mod grammar_review;
pub mod semantic;
pub mod verdict;
#[cfg(all(windows,feature="native-ocr"))]
pub mod legacy;
#[cfg(all(windows,feature="native-ocr"))]
pub mod prepare;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod reread;
#[cfg(all(windows, feature="native-ocr"))]
pub mod execute;
/// Set when the workbench asks for a ticket's answer again.
pub fn redo_key(id:i64)->String{format!("regenerated:{id}")}
/// Whether the answer about to be written is the ticket's first. One asked for again in the
/// workbench is not: someone was not satisfied, so it is written at full depth.
pub fn first_draft(db:&rusqlite::Connection,id:i64)->Result<bool>{
    Ok(crate::cursor::ledger::kv(db,&redo_key(id)).map_err(|e|e.to_string())?.is_none())
}
pub(crate) static RULES:std::sync::LazyLock<Value>=std::sync::LazyLock::new(||serde_json::from_str(include_str!("../resources/answer_review.json")).unwrap());
pub struct Review<'a>{
    pub cfg:&'a crate::config::Settings,pub db:&'a rusqlite::Connection,pub row:&'a Value,pub index:usize,pub total:usize,
}
impl Review<'_>{
    pub(crate) fn event(&self,level:&str,msg:&str)->Result<()>{
        let at=chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs,false);
        crate::cursor::delivery::event(self.db,&at,level,msg,self.row).map_err(|e|e.to_string())
    }
    fn activity(&self,what:&str)->Result<()>{
        let id=self.row["id"].as_i64().ok_or("工单缺少编号")?;
        let data=serde_json::json!({"what":what,"group":self.row["group_name"],"question_id":id,"since":chrono::Utc::now().timestamp_micros() as f64/1e6});
        self.db.execute("INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![format!("activity:model:{id}"),data.to_string()]).map_err(|e|e.to_string())?;Ok(())
    }
}

pub type Result<T>=std::result::Result<T,String>;
pub trait Models{
    fn answer(&mut self,question:&Value,task:&mut Value,index:usize,total:usize)->Result<String>;
    fn verdict(&mut self,question:&Value,task:&Value,ours:&Value,evidence:&Value,analysis:&str,model:&str)->Result<Value>;
    fn classify(&mut self,question:&Value)->Result<Value>;
    fn resend_request(&mut self,student:&str,detail:&str,fixed:&str)->Result<String>;
    fn human_sentence(&mut self,sentence:&str)->Result<String>;
}
fn s<'a>(v:&'a Value,k:&str)->&'a str{v[k].as_str().unwrap_or_default()}
fn list(v:&Value)->&[Value]{v.as_array().map(Vec::as_slice).unwrap_or_default()}
fn set(v:&Value)->BTreeSet<i64>{list(v).iter().filter_map(Value::as_i64).collect()}
fn words(p:&str,text:&str)->Vec<String>{rx(p).find_iter(text).flatten().map(|m|m.as_str().to_lowercase()).collect()}
fn yes(p:&str,t:&str)->bool{rx(p).is_match(t).unwrap_or(false)}
fn number_keys(v:&Value)->Vec<String>{let mut keys:Vec<_>=v.as_object().into_iter().flat_map(|m|m.keys()).cloned().collect();keys.sort_by_key(|s|s.parse::<i64>().unwrap_or(i64::MAX));keys}

