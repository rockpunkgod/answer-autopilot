//! The marker and the exact saved response form one idempotent original-image lookup.
use answer_vision::writing::spaced_json;
use chrono::{DateTime, Utc};
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use std::{fs::{self,File,OpenOptions},io::Write,path::{Path,PathBuf},thread,time::{Duration,Instant}};

pub const PROTOCOL:&str="14.53.0";
pub const MAX_RESPONSE:usize=6*1024*1024;
pub fn sha(bytes:impl AsRef<[u8]>)->String{format!("{:x}",Sha256::digest(bytes))}
fn timestamp()->String{Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros,false)}
pub fn save(path:&Path,v:&Value)->Result<(),String>{
    let (mut tmp,target)=answer_vision::photos::stage_beside(path).map_err(|e|e.to_string())?;
    let mut sorted=v.clone();sorted.sort_all_objects();
    tmp.write_all(spaced_json(&sorted).as_bytes()).and_then(|_|tmp.as_file().sync_all()).map_err(|e|e.to_string())?;
    tmp.persist(target).map_err(|e|e.to_string())?;Ok(())
}
pub(super) fn hold(path:&Path,timeout:Duration)->Result<File,String>{
    let mut file=OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(|e|e.to_string())?;
    let until=Instant::now()+timeout;
    loop{
        match file.try_lock(){
            Ok(())=>{if file.metadata().map_err(|e|e.to_string())?.len()==0 {file.write_all(b"0").and_then(|_|file.flush()).map_err(|e|e.to_string())?}return Ok(file)},
            Err(std::fs::TryLockError::WouldBlock) if Instant::now()<until=>thread::sleep(Duration::from_millis(20)),
            Err(std::fs::TryLockError::WouldBlock)=>return Err("Resource busy; bounded wait expired".into()),
            Err(e)=>return Err(e.to_string()),
        }
    }
}
pub fn validate(result:&Value,image_hash:&str)->Result<(),String>{
    if !result.is_object()||result["metadata"]["imageSha256"]!=image_hash||result["metadata"]["protocolVersion"]!=PROTOCOL||!result["decoded"].is_object()||result["summary"]["matchCount"].as_u64().is_none(){return Err("ZYB_RESPONSE_IMAGE_OR_PROTOCOL_MISMATCH".into())}Ok(())
}
fn artifacts(dir:&Path,image_hash:&str)->(PathBuf,PathBuf,PathBuf){
    let key=sha(format!("zyb:{PROTOCOL}:{image_hash}"));
    (dir.join(format!("{key}.intent.json")),dir.join(format!("{key}.response.json")),dir.join(format!("{key}.lock")))
}
fn load(path:&Path)->Result<Value,String>{serde_json::from_slice(&fs::read(path).map_err(|e|e.to_string())?).map_err(|e|e.to_string())}
pub fn forget(dir:&Path,image_hash:&str)->Result<bool,String>{
    fs::create_dir_all(dir).map_err(|e|e.to_string())?;
    let (marker,response,lock)=artifacts(dir,image_hash);
    let _held=hold(&lock,Duration::from_secs(5))?;
    if !marker.exists(){return Ok(false)}
    let prior=load(&marker)?;
    if prior["state"]!="FINISHED"||prior["image_sha256"]!=image_hash{return Ok(false)}
    if response.exists(){
        let name=response.file_name().and_then(|x|x.to_str()).ok_or("invalid cache path")?.replace(".response.json",".degraded.json");
        let destination=dir.join(name);
        fs::rename(response,destination).map_err(|e|e.to_string())?;
    }
    fs::remove_file(marker).map_err(|e|e.to_string())?; Ok(true)
}
pub fn call_once(dir:&Path,image:&[u8],cached_only:bool,request:impl FnOnce(&[u8])->Result<Value,String>)->Result<(Value,Value),String>{
    fs::create_dir_all(dir).map_err(|e|e.to_string())?;
    let hash=sha(image);
    let(marker,response,lock)=artifacts(dir,&hash);
    let _held=hold(&lock,Duration::from_millis(100))?;
    let mut prior=if marker.exists(){load(&marker)?}else{Value::Null};
    if !prior.is_null() && (prior["image_sha256"]!=hash || prior["protocol"]!=PROTOCOL){return Err("ZYB_SEARCH_JOURNAL_CHANGED".into())}
    let reused=!prior.is_null() && response.exists();
    let result=if reused{
        let raw=fs::read(&response).map_err(|e|e.to_string())?;
        let digest=sha(&raw);
        if raw.len()>MAX_RESPONSE || prior.get("response_sha256").is_some_and(|v|v!=&digest){return Err("ZYB_SAVED_RESPONSE_CHANGED".into())}
        let result:Value=serde_json::from_slice(&raw).map_err(|e|e.to_string())?;
        validate(&result,&hash)?;
        if prior["state"]!="FINISHED"{
            prior["state"]=json!("FINISHED");prior["response_sha256"]=json!(digest);prior["recovered_saved_response_at"]=json!(timestamp());save(&marker,&prior)?;
        }
        result
    }else{
        if cached_only{return Err("ZYB_RESULT_NOT_CACHED".into())}
        let attempts=prior["attempts"].as_u64().filter(|x|*x>0).unwrap_or(if prior.is_null(){0}else{1});
        if !prior.is_null(){
            let last=prior["started_at"].as_str().and_then(|v|DateTime::parse_from_rfc3339(v).ok()).map_or(0.,|v|v.timestamp_micros() as f64/1e6);
            if super::wall_now()-last < if attempts<3 {60.}else{3600.}{return Err("ZYB_RETRY_WAIT".into())}
        }
        prior=json!({"state":"INTENT","protocol":PROTOCOL,"image_sha256":hash,"attempts":attempts+1,"started_at":timestamp()});
        save(&marker,&prior)?;
        let result=(||{let result=request(image)?;validate(&result,&hash)?;save(&response,&result)?;
            prior["state"]=json!("FINISHED");prior["response_sha256"]=json!(sha(fs::read(&response).map_err(|e|e.to_string())?));prior["finished_at"]=json!(timestamp());
            save(&marker,&prior)?;Ok::<_,String>(result)})();
        if let Err(ref failure)=result{
            prior["state"]=json!("UNKNOWN");prior["error_type"]=json!(if failure.starts_with("ZYB_RESPONSE_IMAGE_OR_"){"ValueError"}else if failure.starts_with("ZYB_"){"ZybUnavailable"}else{"OSError"});
            save(&marker,&prior)?;
        }
        result?
    };
    // Canonical storage paths may traverse a junction; omit Windows' synthetic UNC prefix in the receipt.
    let absolute=marker.canonicalize().map_err(|e|e.to_string())?;
    let path=absolute.to_string_lossy();
    Ok((result,json!({"journal":path.strip_prefix(r"\\?\").unwrap_or(&path),"response_sha256":prior["response_sha256"],"reused":reused,"state":prior["state"]})))
}
