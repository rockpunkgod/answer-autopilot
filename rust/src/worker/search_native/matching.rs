use crate::cursor::fingerprint::{shared_run,text_key};
use regex::Regex;
use serde_json::{Value,json};
use std::{collections::{BTreeSet,HashSet},sync::LazyLock};
#[path="../../../shared/sequence.rs"] mod sequence;
use sequence::Matcher;

pub(super) fn aligned_blocks(first: &str, second: &str) -> Vec<(usize, usize, usize)> {
    Matcher::new(first, second, false).blocks()
}

fn on_photo(piece:&str,photo:&[char])->f64{
    let p:Vec<_>=piece.chars().collect();
    if p.len()<8{return 0.}
    let m=Matcher::from_parts(p.clone(),photo.to_vec(),false);
    let(a,b,n)=m.longest(0,p.len(),0,photo.len());
    if n<6{return 0.}
    let start=b.saturating_sub(a+8);let end=photo.len().min(start+p.len()+16);
    let blocks=Matcher::from_parts(p.clone(),photo[start..end].to_vec(),false).blocks();
    blocks.iter().filter(|b|b.2>=4).map(|b|b.2).sum::<usize>() as f64/p.len() as f64
}
pub fn confirm(raw:&str,candidates:&[Value])->(Vec<Value>,usize){
    let photo=text_key(raw);let p:Vec<_>=photo.chars().collect();
    if p.len()<40{return (vec![],0)}
    let mut matches=Vec::new();let mut best=0;
    for c in candidates{
        let t=text_key(c["text"].as_str().unwrap_or(""));if t.is_empty(){continue}
        let m=Matcher::new(&photo,&t,false);let longest=m.longest(0,m.a.len(),0,m.b.len()).2;
        best=best.max(longest);if longest<100{continue}
        let covered=m.blocks().iter().filter(|b|b.2>=8).map(|b|b.2).sum::<usize>()as f64/p.len()as f64;
        if longest>=150 || covered>=0.5 {
            matches.push(json!({"candidate_id":c["hint_id"],"mapping":format!("原文逐字一致：连续 {longest} 字，覆盖照片文字 {:.0}%",covered*100.),"reason":format!("照片文字与候选原文连续 {longest} 字完全相同")}));
        }
    }
    if !matches.is_empty()||best<40{return (matches,best)}
    for c in candidates{
        let mut found=0;
        for q in c["questions"].as_array().into_iter().flatten(){
            let stem=text_key(q["stem"].as_str().unwrap_or(""));
            if stem.chars().count()<15 || on_photo(&stem,&p)<0.85 {continue}
            let seen=q["options"].as_object().into_iter().flatten().filter(|(_,v)|on_photo(&text_key(v.as_str().unwrap_or("")),&p)>=0.85).count();
            if seen>=2{found+=1}
        }
        if found>=2{
            let run=shared_run(&photo,&text_key(c["passage"].as_str().unwrap_or("")));
            if run>=40{matches.push(json!({"candidate_id":c["hint_id"],"mapping":format!("题干和选项逐字一致：{found} 道题；原文连续 {run} 字一致"),"reason":format!("照片上有候选原题的 {found} 道题（题干和选项），原文也有连续 {run} 字相同")}))}
        }
    }(matches,best)
}
static WORD:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[A-Za-z]+(?:['’][A-Za-z]+)*|[0-9]+").unwrap());
pub fn printed_excerpt(candidate:&Value,transcriptions:&[&str])->String{
    let text=candidate["text"].as_str().unwrap_or("");let positions:Vec<_>=WORD.find_iter(text).collect();
    let words:Vec<_>=positions.iter().map(|m|m.as_str().to_ascii_lowercase()).collect();
    let mut spans=BTreeSet::new();let mut seen=HashSet::new();
    for raw in transcriptions.iter().copied().filter(|r|!r.is_empty()&&seen.insert(*r)){
        let observed:Vec<_>=WORD.find_iter(raw).map(|m|m.as_str().to_ascii_lowercase()).collect();
        let first=words.iter().map(String::as_str).collect();let second=observed.iter().map(String::as_str).collect();
        for(a,_,size)in Matcher::from_parts(first,second,false).blocks(){
            if size>=6 && words[a..a+size].iter().map(|s|s.chars().count()).sum::<usize>()>=30{spans.insert((a,a+size));}
        }
    }
    let mut merged:Vec<(usize,usize)>=Vec::new();
    for(a,b)in spans{if let Some(last)=merged.last_mut()&&a<=last.1{last.1=last.1.max(b)}else{merged.push((a,b))}}
    merged.into_iter().map(|(a,b)|&text[positions[a].start()..positions[b-1].end()]).collect::<Vec<_>>().join("\n[…]\n")
}
