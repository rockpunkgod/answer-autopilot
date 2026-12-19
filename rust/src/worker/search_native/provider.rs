//! Read bounded search responses from the configured loopback service and retain original-photo provenance.
use super::{journal,wall_now};
use answer_vision::{upload::fit_for_upload,writing::spaced_json};
use chrono::DateTime;
use regex::Regex;
use reqwest::{blocking::Client,redirect::Policy};
use serde_json::{json,Value};
use std::{borrow::Cow,collections::HashSet,fs,io::Read,path::Path,sync::{LazyLock,Mutex},time::{Duration,Instant}};

pub mod projection;
const BOUNDARY:&str="----answer-agent-zyb";
static RATE_UNTIL:Mutex<Option<Instant>>=Mutex::new(None);
static ERROR_CODE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^HTTP ([1-5][0-9]{2}): ").unwrap());
pub struct ZybConfig{
    pub enabled:bool,pub allow_image_upload:bool,pub endpoint:String,pub timeout_seconds:f64,pub max_images:usize,
    pub authorized_image_sha256:Option<Vec<String>>,
}
impl Default for ZybConfig{fn default()->Self{Self{enabled:false,allow_image_upload:false,endpoint:"http://127.0.0.1:8080/v1/search".into(),timeout_seconds:30.,max_images:3,authorized_image_sha256:None}}}
impl ZybConfig{
    fn port(&self)->Result<u16,String>{
        if self.enabled && !self.allow_image_upload{return Err("ZYB_IMAGE_UPLOAD_NOT_AUTHORIZED".into())}
        let port=self.endpoint.strip_prefix("http://127.0.0.1:").and_then(|s|s.strip_suffix("/v1/search")).and_then(|p|p.parse::<u16>().ok()).filter(|p|*p>0).ok_or("ZYB_LOOPBACK_ENDPOINT_REQUIRED")?;
        if !(1.0..=120.0).contains(&self.timeout_seconds){return Err("ZYB_TIMEOUT_OUT_OF_BOUNDS".into())}
        if !(1..=6).contains(&self.max_images){return Err("ZYB_IMAGE_LIMIT_OUT_OF_BOUNDS".into())}
        if let Some(ids)=&self.authorized_image_sha256{
            if !(1..=100).contains(&ids.len())||ids.iter().collect::<HashSet<_>>().len()!=ids.len()||ids.iter().any(|v|v.len()!=64||!v.bytes().all(|b|matches!(b,b'0'..=b'9'|b'a'..=b'f'))){return Err("ZYB_IMAGE_AUTHORIZATION_SCOPE_INVALID".into())}
        }
        Ok(port)
    }
}
pub fn multipart(image:&[u8])->Vec<u8>{
    let mut body=format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"question.jpg\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
    body.extend_from_slice(image);body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());body
}
pub fn http_error(status:u16,body:&[u8])->String{
    if status==502 && body.len()<=4096 && let Ok(v)=serde_json::from_slice::<Value>(body)
        && v["error"]=="upstream_error" && let Some(msg)=v["message"].as_str(){
            if let Some(c)=ERROR_CODE.captures(msg){return format!("ZYB_UPSTREAM_HTTP_{}",&c[1])}
            if msg.starts_with("网络请求失败："){return "ZYB_UPSTREAM_NETWORK_FAILURE".into()}
        }
    format!("ZYB_HTTP_{status}")
}
pub(super) fn waiting()->bool{RATE_UNTIL.lock().unwrap_or_else(|e|e.into_inner()).is_some_and(|t|Instant::now()<t)}
/// What the service answers in place of a question once it no longer serves a client without
/// an account (2026-12-19: 24 of 29 photos, some beside made-up questions). The local service
/// has no account to sign in with, and nothing here works round the limit: the photo counts as
/// not searched, and no other is uploaded for an hour.
pub(super) const LOGIN_REQUIRED:&str="ZYB_LOGIN_REQUIRED";
fn login_required(data:&Value)->bool{
    match data{
        // The reply is a piece of a web page, with tags inside the brackets of its heading.
        Value::String(s)=>s.contains("登录")&&{
            let shown=projection::ANY_TAG.replace_all(s,"");
            shown.contains("【登录提醒】")&&shown.contains("个人中心登录")
        },
        Value::Array(v)=>v.iter().any(login_required),
        Value::Object(v)=>v.values().any(login_required),
        _=>false,
    }
}
fn rate_limit(status:u16,error:&str,header:Option<&str>){
    if status!=429 && error!="ZYB_UPSTREAM_HTTP_429"{return}
    let seconds=(status==429).then_some(header).flatten().and_then(|s|{
        let s=s.trim();
        if !s.is_empty() && s.bytes().all(|b|b.is_ascii_digit()){s.parse::<f64>().ok().filter(|x|x.is_finite())}
        else{DateTime::parse_from_rfc2822(s).ok().map(|dt|(dt.timestamp() as f64-wall_now()).max(0.))}
    }).unwrap_or(600.);
    pause(seconds);
}
fn pause(seconds:f64){
    let now=Instant::now();
    let next=Duration::try_from_secs_f64(seconds).ok().and_then(|d|now.checked_add(d)).unwrap_or(now+Duration::from_secs(86400*365*100));
    let mut until=RATE_UNTIL.lock().unwrap_or_else(|e|e.into_inner());*until=Some(until.map_or(next,|x|x.max(next)));
}
pub fn post_search(config:&ZybConfig,image:&[u8])->Result<Value,String>{
    let port=config.port()?;
    if waiting(){return Err("ZYB_RATE_LIMIT_WAIT".into())}
    let err=|_|"ZYB_RESPONSE_UNAVAILABLE".to_owned();
    let client=Client::builder().no_proxy().redirect(Policy::none()).timeout(Duration::from_secs_f64(config.timeout_seconds)).build().map_err(err)?;
    let response=client.post(format!("http://127.0.0.1:{port}/v1/search")).header("Content-Type",format!("multipart/form-data; boundary={BOUNDARY}")).body(multipart(image)).send().map_err(err)?;
    let status=response.status().as_u16();
    let mut body=Vec::new();
    if status!=200{
        let retry=response.headers().get("Retry-After").and_then(|v|v.to_str().ok()).map(str::to_owned);
        response.take(4097).read_to_end(&mut body).map_err(|_|"ZYB_RESPONSE_UNAVAILABLE")?;
        let error=http_error(status,&body);rate_limit(status,&error,retry.as_deref());return Err(error)
    }
    response.take(journal::MAX_RESPONSE as u64+1).read_to_end(&mut body).map_err(|_|"ZYB_RESPONSE_UNAVAILABLE")?;
    if body.len()>journal::MAX_RESPONSE{return Err("ZYB_RESPONSE_TOO_LARGE".into())}
    let data=serde_json::from_slice::<Value>(&body).ok().filter(Value::is_object).ok_or("ZYB_RESPONSE_UNAVAILABLE")?;
    if login_required(&data){pause(3600.);return Err(LOGIN_REQUIRED.into())}
    Ok(data)
}
pub fn project(record:&mut Value,data:&Value,hash:&str)->Result<(),String>{
    journal::validate(data,hash)?;
    if login_required(&data["decoded"]){return Err(LOGIN_REQUIRED.into())}
    let count=data["summary"]["matchCount"].as_u64().ok_or("ZYB_MATCH_COUNT_INVALID")?;
    let (full,hints,keys,analyses)=if count>0{projection::extract(&data["decoded"])}else{(vec![],vec![],json!({}),json!({}))};
    let mut sorted=data.clone();sorted.sort_all_objects();
    record["status"]=json!(if !hints.is_empty(){"QUESTION_HINTS"}else if count>0{"MATCH_NO_TEXT"}else{"NO_MATCH"});
    record["match_count"]=json!(count);
    record["subject"]=json!(data["summary"]["subject"].as_str().unwrap_or("").chars().take(40).collect::<String>());
    record["question_hints"]=json!(hints);record["question_candidates"]=json!(full);
    record["answer_keys"]=keys;record["answer_analyses"]=analyses;record["response_sha256"]=json!(journal::sha(spaced_json(&sorted)));
    Ok(())
}
pub type Sender<'a>=dyn Fn(&ZybConfig,&[u8])->Result<Value,String>+'a;
fn envelope() -> Value {
    json!({"provider":"zyb-search-api","protocol":journal::PROTOCOL,"status":"DISABLED","attempted":false,"images":[],"unverified_hints_only":true})
}
pub fn search_originals(snapshot:&Value,config:&ZybConfig,dir:&Path,send:Option<&Sender<'_>>,cached_only:bool,skip_unauthorized:bool)->Result<Value,String>{
    config.port()?;
    let result=envelope();
    if !config.enabled || (snapshot["simulated"]==true&&send.is_none()){return Ok(result)}
    let attachments=snapshot.get("attachments").map(Value::as_array).unwrap_or(None);
    if snapshot.get("attachments").is_some()&&attachments.is_none(){return Err("ZYB_ATTACHMENT_SCHEMA_INVALID".into())}
    let mut files=Vec::new();
    for item in attachments.into_iter().flatten(){
        let path=Path::new(item["path"].as_str().ok_or("ZYB_ATTACHMENT_SCHEMA_INVALID")?).canonicalize().map_err(|e|e.to_string())?;
        if !path.is_file() || !matches!(path.extension().and_then(|e|e.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),"jpg"|"jpeg"|"png"|"webp"){continue}
        let size=fs::metadata(&path).map_err(|e|e.to_string())?.len();if !(1..=12*1024*1024).contains(&size){continue}
        let raw=fs::read(path).map_err(|e|e.to_string())?;
        let digest=journal::sha(&raw);if item["sha256"]!=digest{return Err("ZYB_ORIGINAL_IMAGE_CHANGED".into())}
        files.push((raw,digest));if files.len()>=config.max_images{break}
    }
    search_files(files,config,dir,send,cached_only,skip_unauthorized,result)
}

// A locally rendered page never has to be written back to a student's file,
// or reopened by a path supplied in an old receipt.
pub(super) fn search_rendered(
    jpeg: Vec<u8>,
    config: &ZybConfig,
    dir: &Path,
    send: Option<&Sender<'_>>,
    cached_only: bool,
) -> Result<Value, String> {
    config.port()?;
    if !config.enabled || !(1..=12 * 1024 * 1024).contains(&jpeg.len()) {
        return Err("ZYB_RENDER_NOT_AVAILABLE".into());
    }
    let digest = journal::sha(&jpeg);
    search_files(vec![(jpeg, digest)], config, dir, send, cached_only, false, envelope())
}

fn search_files(
    files: Vec<(Vec<u8>, String)>,
    config: &ZybConfig,
    dir: &Path,
    send: Option<&Sender<'_>>,
    cached_only: bool,
    skip_unauthorized: bool,
    mut result: Value,
) -> Result<Value, String> {
    if files.is_empty(){result["status"]=json!("NO_SUPPORTED_IMAGE");return Ok(result)}
    if config.authorized_image_sha256.as_ref().is_some_and(|scope|files.iter().any(|(_,h)|!scope.contains(h))){
        if skip_unauthorized{result["status"]=json!("UPLOAD_NOT_AUTHORIZED");result["reason"]=json!("Reviewed test-image grant does not cover these images");return Ok(result)}
        return Err("ZYB_IMAGE_OUTSIDE_AUTHORIZED_SCOPE".into())
    }
    result["attempted"]=json!(true);
    let mut records=Vec::new();
    for (image,digest) in files{
        let mut record=json!({"image_sha256":digest,"status":"UNAVAILABLE","question_hints":[]});
        let attempt=(||{
            let upload=fit_for_upload(&image,1600,1_000_000).map_err(|e|e.to_string())?;
            let hash=journal::sha(&upload);
            if matches!(&upload,Cow::Owned(_)){record["uploaded_copy"]=json!({"sha256":hash,"bytes":upload.len()})}
            let data=match (send,cached_only){
                (Some(dispatch),false)=>dispatch(config,&upload)?,
                _=>{
                    let cooling=!cached_only && waiting();
                    let(data,proof)=journal::call_once(dir,&upload,cached_only||cooling,|content|post_search(config,content)).map_err(|e|if cooling && e=="ZYB_RESULT_NOT_CACHED"{"ZYB_RATE_LIMIT_WAIT".to_owned()}else{e})?;
                    record["persistent_search"]=proof;data
                }
            };
            let read=project(&mut record,&data,&hash);
            // Answers saved before the notice was known must not be replayed for good.
            if read.as_ref().is_err_and(|e|e==LOGIN_REQUIRED){let _=journal::forget(dir,&hash);}
            read
        })();
        if let Err(e)=attempt{record["status"]=json!("UNAVAILABLE");record["error"]=json!(e)}
        records.push(record);
    }
    result["status"]=json!(["QUESTION_HINTS","UNAVAILABLE","MATCH_NO_TEXT"].into_iter().find(|s|records.iter().any(|r|r["status"]==*s)).unwrap_or("NO_MATCH"));
    result["images"]=json!(records);Ok(result)
}
