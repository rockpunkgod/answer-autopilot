//! Recover English paragraphs from the photographed columns, preserving section and question boundaries.
use crate::{detector::{PageOcr,Row},paper,photos::{self,PhotoResult}};
use image::{RgbImage,imageops::crop_imm};
use std::{collections::VecDeque,path::Path,sync::{LazyLock,Mutex}};
use regex::Regex;
use serde_json::{Value,json};

static ENG:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[A-Za-z]{2,}").unwrap());
static STEM:LazyLock<Regex>=LazyLock::new(||Regex::new(r"(?i)^(?:(?:[A-D]\s*)?[(（]?(\d{1,2})[)）.．、\s]+)?(What|Which|Why|How|Who|Where|When|According|Based|In paragraph|The underlined)\b").unwrap());
static CHOICE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^\s*(?:[A-D][.．、]\s*[A-Za-z]|[A-D]\s+[A-Z][a-z])").unwrap());
static DIGIT:LazyLock<Regex>=LazyLock::new(||Regex::new(r"\d{1,2}").unwrap());
static TOKEN:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[A-Za-z0-9]+(?:['’][A-Za-z]+)?").unwrap());
static END:LazyLock<Regex>=LazyLock::new(||Regex::new(r#"[.!?]["”']?\z"#).unwrap());
static LAST:LazyLock<Regex>=LazyLock::new(||Regex::new(r"\s+\S+\z").unwrap());
static HEADING:LazyLock<Regex>=LazyLock::new(||Regex::new(r"^[A-D]\s*[*★☆]*\z").unwrap());
static NEW:LazyLock<Regex>=LazyLock::new(||Regex::new(r#"^["“‘']?(?:[A-Z][a-z]|[AI]\s)"#).unwrap());
static LABEL:LazyLock<Regex>=LazyLock::new(||Regex::new(r"([A-D])[.．、]\s*[A-Za-z]").unwrap());
static SECTION:LazyLock<Regex>=LazyLock::new(||Regex::new(r"共\s*\d+\s*小题|每小题").unwrap());
static PAGE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"\d+\s*[—–-]+\s*\d+\s+[\u4e00-\u9fff]").unwrap());
fn words(t:&str)->usize{ENG.find_iter(t).count()}
fn median(mut v:Vec<f64>)->f64{v.sort_by(f64::total_cmp);if v.is_empty(){0.}else{(v[(v.len()-1)/2]+v[v.len()/2])/2.}}
pub(crate) fn gutter(rows:&[Row],w:i32)->Option<i32>{
    if let Some(g)=paper::gutter(&rows.iter().collect::<Vec<_>>(),0,w){return Some(g)}
    let width=f64::from(w);
    let spans=rows.iter().filter(|(b,t,s)|*s>=0.65&&words(t)>=3&&f64::from(b[2]-b[0])>=0.21*width).map(|(b,_,_)|(f64::from(b[0]),f64::from(b[2]))).collect::<Vec<_>>();
    let mut best=None;
    for x in ((0.32*width) as i32..(0.71*width) as i32).step_by(((0.005*width)as usize).max(1)){
        let x=f64::from(x);
        let l=spans.iter().map(|v|v.1).filter(|b|x-0.024*width<=*b&&*b<=x).collect::<Vec<_>>();
        let r=spans.iter().map(|v|v.0).filter(|a|x<=*a&&*a<=x+0.024*width).collect::<Vec<_>>();
        let n=l.len().min(r.len());if n<4{continue}
        let bridges=spans.iter().filter(|(a,b)|*a<x-0.08*width&&*b>x+0.08*width).count();if bridges>=n*2{continue}
        let merit=(n,l.len()+r.len(),-(bridges as i32));if best.as_ref().is_none_or(|(old,_)|merit>*old){best=Some((merit,((median(l)+median(r))/2.) as i32));}
    }best.map(|(_,x)|x)
}
type Line=(f64,i32,i32,String);
fn rows_for_column(rows:&[Row],w:f64)->Vec<Line>{
    let anchors=rows.iter().filter(|(b,t,s)|*s>=0.63&&f64::from(b[2]-b[0])>w*0.41&&words(t)>=4).map(|v|v.0).collect::<Vec<_>>();
    if anchors.len()<4{return vec![]}
    let left=median(anchors.iter().map(|b|f64::from(b[0])).collect());let right=median(anchors.iter().map(|b|f64::from(b[2])).collect());
    let mut chosen=rows.iter().filter(|(b,t,s)|{let x=f64::from(b[0]+b[2])/2.;*s>=0.55&&left-0.23*w<x&&x<=right+0.05*w&&(f64::from(b[2])>=left+0.04*w||DIGIT.is_match(t))}).collect::<Vec<_>>();
    chosen.sort_by_key(|(b,_,_)|(b[1]+b[3],b[0]));
    let mut lines:Vec<(f64,Vec<(i32,i32,&str)>)>=Vec::new();
    for (b,t,_) in chosen{
        let y=f64::from(b[1]+b[3])/2.;let frag=(b[0],b[2],t.trim());
        if let Some((yy,frags))=lines.last_mut()&&(y-*yy).abs()<=f64::from(b[3]-b[1])*0.46{frags.push(frag);}else{lines.push((y,vec![frag]));}
    }
    lines.into_iter().map(|(y,mut parts)|{
        parts.sort_unstable();let mut lo=0;let mut hi=parts.len()-1;
        while hi>lo&&f64::from(parts[lo].1)<left&&f64::from(parts[lo+1].0-parts[lo].1)>w*0.1{lo+=1}
        while hi>lo&&f64::from(parts[hi].0)>right&&f64::from(parts[hi].0-parts[hi-1].1)>w*0.1{hi-=1}
        (y,parts[lo].0,parts[hi].1,parts[lo..=hi].iter().map(|v|v.2).collect::<Vec<_>>().join(" "))
    }).collect()
}
fn lines(rows:&[Row],width:u32)->Vec<(String,bool)>{
    let w=f64::from(width);let all=rows_for_column(rows,w);
    all.iter().enumerate().map(|(i,(y,x,_,t))|{
        let neighbors=all[i.saturating_sub(6)..(i+7).min(all.len())].iter().filter(|(yy,xx,last,line)|yy!=y&&f64::from(last-xx)>=w*0.48&&words(line)>=4).map(|v|(v.0,f64::from(v.1))).collect::<Vec<_>>();
        let slopes=neighbors.windows(2).filter_map(|v|{let[(ya,a),(yb,b)]=v else{unreachable!()};(*yb>*ya&&(b-a).abs()<=w*0.035).then(||(b-a)/(yb-ya))}).collect();
        let slope=median(slopes);let mut starts=neighbors.iter().map(|(yy,xx)|xx+slope*(y-yy)).collect::<Vec<_>>();starts.sort_by(f64::total_cmp);
        (t.clone(),starts.len()>=3&&f64::from(*x)-starts[starts.len()/4]>w*0.040)
    }).collect()
}
fn join_tiles(left:&str,right:&str)->Option<String>{
    let a=TOKEN.find_iter(left).collect::<Vec<_>>();let b=TOKEN.find_iter(right).take(13).collect::<Vec<_>>();let start=a.len().saturating_sub(13);
    let (mut best,mut ai,mut bi)=(0,0,0);
    for i in start..a.len(){for j in 0..b.len(){
        let length=a[i..].iter().zip(&b[j..]).take_while(|(x,y)|x.as_str().replace('’',"'").eq_ignore_ascii_case(&y.as_str().replace('’',"'"))).count();
        if length>best{best=length;ai=i;bi=j;}
    }}
    if best<2||bi>3||a.len()-ai-best>3{None}else{Some(format!("{}{}",&left[..a[ai].start()],&right[b[bi].start()..]))}
}
struct Anchor{y:f64,tile:usize,first:(i32,i32),last:(i32,i32),text:String}
fn sparse(ocr:&mut PageOcr,page:&RgbImage,mut rows:Vec<Row>)->PhotoResult<Vec<Row>>{
    let w=f64::from(page.width());let h=f64::from(page.height());
    let Some(end)=rows.iter().filter(|(_,t,s)|*s>=0.6&&STEM.captures(t.trim()).is_some_and(|m|m.get(1).is_some())).map(|v|v.0[1]).min()else{return Ok(rows)};
    let region=rows.iter().filter(|(b,t,s)|b[1]<end&&*s>=0.65&&words(t)>=3).collect::<Vec<_>>();
    let long=region.iter().filter(|(b,_,_)|f64::from(b[2]-b[0])>0.44*w).map(|v|v.0).collect::<Vec<_>>();
    if long.len()<4{return Ok(rows)}
    let mut xs=long.iter().map(|b|b[0]).collect::<Vec<_>>();xs.sort_unstable();
    let x0=((f64::from(xs[xs.len()/5])-0.045*w)as i32).max(0);
    let x1=((median(long.iter().map(|b|f64::from(b[2])).collect())+0.035*w)as i32).min(page.width() as i32);
    let mut mid=region.iter().map(|v|f64::from(v.0[1]+v.0[3])/2.).collect::<Vec<_>>();mid.sort_by(f64::total_cmp);
    let steps=mid.windows(2).map(|a|a[1]-a[0]).filter(|d|*d>=0.009*h&&*d<=0.04*h).collect::<Vec<_>>();
    if steps.len()<3{return Ok(rows)}
    let step=median(steps);let gaps=std::iter::once(0.).chain(mid.iter().copied()).zip(&mid).filter(|(a,b)|**b-*a>step*2.8).collect::<Vec<_>>();
    if gaps.is_empty()||f64::from(x1-x0)<=0.45*w{return Ok(rows)}
    let y0=((gaps[0].0-step)as i32).max(0);let y1=((*gaps.last().unwrap().1+step)as i32).min(end);if y1<=y0{return Ok(rows)}
    let span=x1-x0;let tile=(0.32*f64::from(span)) as i32;let mut found:Vec<Anchor>=vec![];
    for i in 0..5{
        let x=x0+(i*(span-tile))/4;
        let patch=crop_imm(page,x as u32,y0 as u32,tile as u32,(y1-y0)as u32).to_image();
        for(b,t,score)in ocr.rows(&patch,true,false)?{
            let y=f64::from(y0)+f64::from(b[1]+b[3])/2.;
            if score<0.70||words(&t)<2||!gaps.iter().any(|(a,z)|a+0.44*step<y&&y<**z-0.44*step){continue}
            if i==0{found.push(Anchor{y,tile:0,first:(b[0]+x,y0+b[1]),last:(b[2]+x,y0+b[3]),text:t});continue}
            let mut nearby=found.iter_mut().filter(|a|a.tile+1==i as usize&&(a.y-y).abs()<step*0.68).collect::<Vec<_>>();nearby.sort_by(|a,b|(a.y-y).abs().total_cmp(&(b.y-y).abs()));
            for a in nearby{if let Some(joined)=join_tiles(&a.text,&t){a.text=joined;a.y=y;a.tile=i as usize;a.last=(b[2]+x,y0+b[3]);break}}
        }
    }
    rows.extend(found.into_iter().filter(|a|words(&a.text)>=4).map(|a|{let t=if a.tile<4&&!END.is_match(&a.text){LAST.replace(&a.text," […]").into_owned()}else{a.text};
        ([a.first.0,a.first.1,a.last.0,a.last.1.max(a.first.1+3)],t,0.75)}));Ok(rows)
}
type Columns=Vec<Vec<(String,bool)>>;
pub fn photo(ocr:&mut PageOcr,path:&Path)->PhotoResult<Columns>{
    type Cached=(photos::PhotoDigest,Columns);
    static CACHE:LazyLock<Mutex<VecDeque<Cached>>>=LazyLock::new(||Mutex::new(VecDeque::new()));
    let (key,bytes)=photos::snapshot(path)?;
    if let Some(cols)=CACHE.lock().unwrap_or_else(|e|e.into_inner()).iter().find(|(k,_)|k==&key).map(|e|e.1.clone()){return Ok(cols)}
    let (_,upright)=ocr.upright(&photos::decode(&bytes)?)?;drop(bytes);
    let page=photos::lanczos_thumbnail(&upright,2200);let raw=ocr.rows(&page,true,false)?;
    let columns=if let Some(g)=gutter(&raw,page.width() as i32){
        let mut cols=vec![];for (a,b) in [(0,g as u32),(g as u32,page.width())]{let p=crop_imm(&page,a,0,b-a,page.height()).to_image();cols.push(lines(&ocr.rows(&p,true,false)?,b-a));}cols
    }else{vec![lines(&sparse(ocr,&page,raw)?,page.width())]};
    let mut cache=CACHE.lock().unwrap_or_else(|e|e.into_inner());cache.push_back((key,columns.clone()));if cache.len()>20{cache.pop_front();}Ok(columns)
}
pub fn blocks(columns:&Columns)->Vec<(Vec<String>,Value)>{
    let mut out=vec![];let mut body:Vec<String>=vec![];let mut questions=json!({});let mut pending=None::<String>;let mut answering=false;let mut after_d=false;
    fn end(body:&mut Vec<String>,qs:&mut Value,out:&mut Vec<(Vec<String>,Value)>){
        if !body.is_empty()||qs.as_object().is_some_and(|m|!m.is_empty()){out.push((std::mem::take(body),std::mem::replace(qs,json!({}))));}
    }
    for col in columns{for(i,(raw,indent))in col.iter().enumerate(){
        let t=raw.trim();
        if HEADING.is_match(t){
            let next=col.get(i+1).map_or("",|v|&v.0);
            if t.chars().count()>1||words(next)>=4&&!CHOICE.is_match(next)&&!STEM.is_match(next){end(&mut body,&mut questions,&mut out);pending=None;answering=false;after_d=false;}
            continue
        }
        if after_d&&*indent&&NEW.is_match(t)&&col.len()>=i+3&&col[i..i+3].iter().all(|(v,_)|words(v)>=4&&!CHOICE.is_match(v)&&!STEM.is_match(v)){
            end(&mut body,&mut questions,&mut out);pending=None;answering=false;
        }
        after_d=false;
        let mut labels=[false;4];for m in LABEL.captures_iter(t){let pos=m.get(0).unwrap().start();if pos==0||!t.as_bytes()[pos-1].is_ascii_alphabetic(){labels[(m[1].as_bytes()[0]-b'A') as usize]=true;}}
        if CHOICE.is_match(t)&&labels.iter().filter(|v|**v).count()>=2{answering=true;pending=None;after_d=labels[3];continue}
        if let Some(m)=STEM.captures(t)&&let Some(number)=m.get(1){
            let stem=&t[m.get(2).unwrap().start()..];let first=stem.split_inclusive('?').next().unwrap_or(stem);
            questions[number.as_str()]=first.into();answering=true;pending=Some(number.as_str().into());continue
        }
        if !answering&&CHOICE.is_match(t)&&col[i+1..(i+5).min(col.len())].iter().any(|v|CHOICE.is_match(&v.0)){
            answering=true;if body.last().is_some_and(|text|text.trim_end().ends_with('?')||words(text)<=2){body.pop();}
        }
        if answering{
            if let Some(n)=&pending&&let Some(part)=questions[n].as_str()&&!part.contains('?')&&!CHOICE.is_match(t)&&part.chars().count()<140{questions[n]=format!("{part} {t}").into();}
            if CHOICE.is_match(t){pending=None;after_d=t.starts_with('D')}
            continue
        }
        if SECTION.is_match(t){body.clear();continue}
        if words(t)>=2&&!PAGE.is_match(t){if *indent||body.is_empty(){body.push(t.into())}else{let prev=body.last_mut().unwrap();prev.push(' ');prev.push_str(t);}}
    }}
    end(&mut body,&mut questions,&mut out);out
}
