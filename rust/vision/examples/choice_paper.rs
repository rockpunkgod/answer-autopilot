//! Frozen originals and saved, local U2 replies only. No network transport is available here.
#[cfg(feature="ocr")]
fn main()->Result<(),Box<dyn std::error::Error+Send+Sync>>{
    use answer_vision::{choice_visual::{self as visual,FigureConfig,Pages},detector::PageOcr,gap_passage,photos::PhotoResult};
    use serde_json::{json,Value};
    use sha2::{Digest,Sha256};
    use std::{collections::BTreeSet,io::{BufRead,Write},path::Path,time::Duration,sync::Mutex};
    let a=std::env::args_os().collect::<Vec<_>>();
    let mut o=PageOcr::open(Path::new(&a[1]),Path::new(&a[2]))?;
    let mut output=std::io::BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines(){
        let v:Value=serde_json::from_str(&line?)?;let mut task=v["task"].clone();
        let p=&v["payload"];let want=serde_json::from_value::<BTreeSet<u32>>(v["wanted"].clone()).unwrap_or_default();
        let ans=match v["op"].as_str().unwrap(){
            "scope"=>{visual::scope_reading_pages(p["image_catalog"].as_array().unwrap(),&mut task,&want);task}
            "notes"=>{let root=Path::new(v["dir"].as_str().unwrap());if !root.join("test-owned").exists(){return Err("test-owned home required".into())}
                let cfg=FigureConfig{data_dir:root.to_path_buf(),u2_model:v["model"].as_str().unwrap_or("").into(),u2_enabled:!v["reply"].is_null(),u2_timeout:Duration::from_secs(30)};
                let calls=Mutex::new(vec![]);let ask=|msg:&Value,effort:Option<&str>,_:Option<Duration>,attempts:u32|->PhotoResult<String>{
                    let content=msg[0]["content"].as_array().unwrap().iter().map(|p|if let Some(url)=p["image_url"]["url"].as_str(){json!(format!("{:x}",Sha256::digest(url.as_bytes())))}else{p["text"].clone()}).collect::<Vec<_>>();
                    calls.lock().unwrap().push(json!([effort,attempts,content]));Ok(v["reply"].to_string())};
                let mut pages=Pages::new();let mut warn=vec![];
                let result=visual::notes(&mut o,p,&task,&want,&cfg,Some(&ask),|s|warn.push(s.to_owned()),(v["direct"]==true).then_some(&mut pages));
                json!({"text":result,"pages":pages,"warn":warn,"calls":*calls.lock().unwrap()})}
            "pages"=>{let pages=serde_json::from_value(v["pages"].clone())?;let figures:Option<Pages>=serde_json::from_value(v["figures"].clone())?;
                let content=visual::page_content(&mut o,p,&pages,"原文",if v["gap"]==true {"七选五"} else {"阅读理解"},figures.as_ref())?;
                content.map_or(Value::Null,|v|json!(v.as_array().unwrap().iter().map(|part|part["image_url"]["url"].as_str().map(|u|json!(format!("{:x}",Sha256::digest(u.as_bytes())))).unwrap_or_else(||part["text"].clone())).collect::<Vec<_>>()))}
            "gap"=>json!(gap_passage::split_gap_passage(&mut o,&v["photo"],v["first"].as_str().unwrap_or(""))),
            _=>return Err("unknown".into())};
        serde_json::to_writer(&mut output,&ans)?;writeln!(output)?;output.flush()?;
    }Ok(())
}
#[cfg(not(feature="ocr"))]fn main(){panic!("OCR required")}

