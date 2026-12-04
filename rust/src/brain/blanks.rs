//! Match a spelling or grammar blank to the printed sentence and separately identify answer grids.
use super::*;
use crate::{config::truthy,materials::fingerprint};
use regex::Match;
const WORD:&str=r"[A-Za-z]+(?:['’-][A-Za-z]+)*";
static WORDS:LazyLock<Regex>=LazyLock::new(||Regex::new(WORD).unwrap());
pub(crate) static SHEETS:LazyLock<Value>=LazyLock::new(||serde_json::from_str(include_str!("../../../helpdesk/autopilot/grammar_transcripts.json")).unwrap());
fn normalized(t:&str)->Vec<String>{WORDS.find_iter(t).map(|m|m.as_str().to_ascii_lowercase()).collect()}
fn identical_edges(a:&Value,b:&Value)->bool{
    for side in ["before","after"]{let mut x=normalized(s(&a[side]));let mut y=normalized(s(&b[side]));if x.is_empty()!=y.is_empty(){return false}
        if side=="before"{x.reverse();y.reverse()}let n=3.min(x.len()).min(y.len());if x[..n]!=y[..n]{return false}}
    let x=s(&a["hint"]);let y=s(&b["hint"]);x.is_empty()||y.is_empty()||x.to_lowercase()==y.to_lowercase()
}
pub fn spelling_task(t:&Value)->bool{
    static SPELL:LazyLock<Regex>=LazyLock::new(||Regex::new(r"单词拼写|词汇拼写|根据(?:汉语|中文)提示(?:写|填)").unwrap());
    matches!(s(&t["type"]),"其他英语问题"|"单词拼写"|"语法填空")&&SPELL.is_match(&["type","material","focus"].map(|k|s(&t[k])).join(" "))
}
fn known(p:&Value)->Option<&'static Value>{let digest=fingerprint(p)?;items(&SHEETS).iter().rev().find(|r|r["photo"]==digest)}
pub(crate) fn unique_reviewed_blank(pages:&[Value],n:u32)->Option<(i64,String)>{
    let mut found=BTreeMap::new();
    for page in pages{
        let sheet=known(page)?;let numbers=sheet["visible_numbers"].as_array()?;
        let count=numbers.iter().filter(|v|**v==n).count();if count==0{continue}
        if count!=1||sheet["blanks"].get(n.to_string()).is_none()||sheet["kind"].as_str().is_some_and(|k|k!="语法填空"){return None}
        found.entry(s(&sheet["photo"])).or_insert((page["image_number"].as_i64()?,sheet["identifiers"][0].as_str()?.to_owned()));
    }
    if found.len()==1{found.into_values().next()}else{None}
}
fn compact(text:&str)->String{text.split_whitespace().collect::<Vec<_>>().join(" ")}
pub fn spelling_evidence(q:&Value,t:&Value,wanted:&BTreeSet<u32>)->Value{
    static ROW:LazyLock<Regex>=LazyLock::new(||Regex::new(r"(?m)^[ \t]*(\d{1,3})[.．、]\s*").unwrap());
    static SECTION:LazyLock<Regex>=LazyLock::new(||Regex::new(r"第[一二三四五六七八九十]+(?:部分|节)").unwrap());
    static SLOT:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[_＿]{2,}\s*[（(]\s*([\u4e00-\u9fff]{1,10})\s*[)）]").unwrap());
    static SENTENCE:LazyLock<Regex>=LazyLock::new(||Regex::new(r"[.!?]\s").unwrap());
    let images=items(&t["images"]);let title=s(&t["material"]).to_lowercase();let mut verified=json!({});let mut hits=json!({});
    for p in items(&q["image_catalog"]).iter().filter(|p|images.contains(&p["image_number"])){
        let Some(sheet)=known(p).filter(|sheet|sheet["kind"]=="单词拼写")else{continue};
        if (truthy(&sheet["mixed"])||images.len()>1)&&!items(&sheet["identifiers"]).iter().any(|n|title.contains(&s(n).to_lowercase())){continue}
        for(n,v)in sheet["blanks"].as_object().into_iter().flatten(){
            if !wanted.is_empty()&&!n.parse().is_ok_and(|x|wanted.contains(&x)){continue}
            let row=json!({"image":p["image_number"],"photo":sheet["photo"],"before":v[0],"after":v[1],"hint":v[2],"verified":true,"context":s(&sheet["context"]),"structure_note":s(&sheet["structure_notes"][n])});
            if let Some(old)=verified.get(n){if old.is_null()||["before","after","hint"].iter().any(|k|old[k]!=row[k]){verified[n]=Value::Null;}}
            else{verified[n]=row;}
        }
    }
    let originals=items(&q["image_catalog"]).iter().map(|p|(&p["image_number"],s(&p["text"])));
    let clean=items(&q["cleaned_images"]).iter().map(|p|(&p["image"],s(&p["text"])));
    for (page,txt)in originals.chain(clean).filter(|(p,_)|images.contains(p)){
        let marks=ROW.captures_iter(txt).collect::<Vec<_>>();
        for(i,m)in marks.iter().enumerate(){
            let n=&m[1];if !wanted.is_empty()&&!n.parse().is_ok_and(|x|wanted.contains(&x)){continue}
            let raw=&txt[m.get(0).unwrap().end()..marks.get(i+1).map_or(txt.len(),|m|m.get(0).unwrap().start())];
            let part=SECTION.split(raw).next().unwrap_or(raw);let mut slots=SLOT.captures_iter(part);let Some(cap)=slots.next()else{continue};if slots.next().is_some(){continue}
            let pos=cap.get(0).unwrap();let before=compact(&part[..pos.start()]);let tail=&part[pos.end()..];let after=compact(&tail[..SENTENCE.find(tail).map_or(tail.len(),|m|m.start()+1)]);
            if before.chars().count()+after.chars().count()>550||WORDS.find_iter(&format!("{before} {after}")).take(4).count()<4{continue}
            if hits.get(n).is_none(){hits[n]=json!([]);}
            hits[n].as_array_mut().unwrap().push(json!({"image":page,"before":before,"after":after,"hint":&cap[1]}));
        }
    }
    let mut out=json!({});for(n,layers)in hits.as_object().into_iter().flatten(){let rows=items(layers);if rows.iter().all(|v|v["image"]==rows[0]["image"]&&identical_edges(v,&rows[0])){out[n]=rows.last().unwrap().clone();}}
    for(n,v)in verified.as_object().into_iter().flatten().filter(|(_,v)|!v.is_null()){
        if items(&hits[n]).iter().any(|i|i["image"]!=v["image"]&&!identical_edges(i,v)){out.as_object_mut().unwrap().remove(n);}else{out[n]=v.clone();}
    }out
}
fn grid_numbers(page:&Value,kind:&str)->(BTreeSet<u32>,bool){
    if let Some(span)=known(page).and_then(|s|s["grids"][kind].as_array())&&let [a,b]=span.as_slice()&&let(Some(a),Some(b))=(a.as_u64(),b.as_u64()){return ((a as u32..=b as u32).collect(),true)}
    static GRID:LazyLock<Regex>=LazyLock::new(||Regex::new(r"(?:答题|答案)区域内作答|超出黑色边框.{0,10}无效").unwrap());
    static HEAD:LazyLock<Regex>=LazyLock::new(||Regex::new(r"语法填空|单词拼写|词汇拼写|第[一二三四五六七八九十]+部分\s*写作").unwrap());
    static CELL:LazyLock<fancy_regex::Regex>=LazyLock::new(||fancy_regex::Regex::new(r"(?<!\d)([1-9]\d{0,2})[.．]").unwrap());
    static FILL:LazyLock<Regex>=LazyLock::new(||Regex::new(&format!(r"^{WORD}(?:\s+{WORD}){{0,2}}\z")).unwrap());
    let txt=s(&page["text"]);let mut out=BTreeSet::new();if !GRID.is_match(txt){return(out,false)}
    let heads=HEAD.find_iter(txt).collect::<Vec<_>>();
    for(i,head)in heads.iter().enumerate(){if head.as_str().replace("词汇拼写","单词拼写")!=kind{continue}
        for line in txt[head.end()..heads.get(i+1).map_or(txt.len(),Match::start)].lines(){
            let marks=CELL.captures_iter(line).flatten().collect::<Vec<_>>();let mut length=0;let mut previous=0;
            for(j,c)in marks.iter().enumerate(){let m=c.get(0).unwrap();let n=c[1].parse::<u32>().unwrap();let cell=&line[m.end()..marks.get(j+1).map_or(line.len(),|c|c.get(0).unwrap().start())];
                if !FILL.is_match(cell.trim()){length=0;continue}if n!=previous+1{length=0}previous=n;length+=1;if length>=3{out.extend(n-2..=n)}
            }
        }
    }(out,false)
}
fn join(nums:&BTreeSet<u32>)->String{nums.iter().map(u32::to_string).collect::<Vec<_>>().join("、")}
pub fn grid_note(photos:&[&Value],kind:&str,wanted:&BTreeSet<u32>,anchors:&Value)->String{
    let mut listed=BTreeSet::new();let mut notes=vec![];
    for p in photos{let(mut numbers,verified)=grid_numbers(p,kind);if !wanted.is_empty(){numbers.retain(|n|wanted.contains(n));}
        if numbers.is_empty(){continue}let origin=if verified{"已核原图答题栏"}else{"按卷面填写说明及连续编号识别的答题栏"};
        notes.push(format!("图片{}（{origin}）第{}题。",p["image_number"],join(&numbers)));listed.extend(numbers);
    }
    if notes.is_empty(){return String::new()}
    let confirmed=anchors.as_object().into_iter().flatten().filter(|(_,v)|truthy(&v["verified"])).filter_map(|(n,_)|n.parse::<u32>().ok()).collect::<BTreeSet<_>>();
    notes.push("这些栏位用于记录作答和批改。栏内词只作为卷面填写记录，须与印刷原句、原题答案分别使用。".into());
    let present=&listed & &confirmed;if !present.is_empty(){notes.push(format!("已从题页逐字核到印刷原句的题号：{}。",join(&present)));}
    let missing=&listed - &confirmed;if !missing.is_empty(){notes.push(format!("仍需从其他题面材料核实原句的题号：{}。请核对所问句及提示词，能定位的照常讲；缺少决定性文字的只说明缺哪一题哪句话。",join(&missing)));}
    format!("\n【对应题号的材料来源】\n{}",notes.join("\n"))
}
pub fn sentence(n:&str,v:&Value)->String{format!("{} 〔第{n}空〕 {}",s(&v["before"]).replace("___","〔另一空〕"),s(&v["after"]).replace("___","〔另一空〕"))}
pub fn reviewed(n:&str,v:&Value)->&'static str{
    if !truthy(&v["verified"]){return ""}
    items(&SHEETS).iter().find(|r|r["photo"]==v["photo"]&&r["blanks"][n]==json!([v["before"],v["after"],v["hint"]])).map_or("",|r|s(&r["reviewed_explanations"][n]["source_note"]))
}
pub fn reference_differs(anchor:&Value,passage:&str)->bool{
    if !truthy(&anchor["verified"])||passage.is_empty(){return false}
    let norm=|w:&str|w.to_ascii_lowercase().replace('’',"'");
    let before=normalized(s(&anchor["before"]));let after=normalized(s(&anchor["after"]));
    let left=before.iter().rev().take(5).rev().map(|x|norm(x)).collect::<Vec<_>>();let right=after.iter().take(5).map(|x|norm(x)).collect::<Vec<_>>();
    if left.len().min(right.len())<3{return false}
    let tokens=WORDS.find_iter(passage).collect::<Vec<_>>();let words=tokens.iter().map(|m|norm(m.as_str())).collect::<Vec<_>>();let mut gaps=vec![];
    for i in left.len()..words.len(){if words[i-left.len()..i]!=left{continue}for j in i..(i+6).min(words.len()){if words[j..].starts_with(&right){gaps.push(passage[tokens[i-1].end()..tokens[j].start()].trim());}}}
    let [gap]=gaps.as_slice() else{return false};
    static SLOT:LazyLock<Regex>=LazyLock::new(||Regex::new(&format!(r"^(?:\d{{1,3}}\s*[.)．、]?\s*)?_{{2,}}\s*(?:[（(]\s*({WORD})\s*[)）])?\z")).unwrap());
    static FILLED:LazyLock<Regex>=LazyLock::new(||Regex::new(&format!(r"^{WORD}(?:\s+{WORD}){{0,3}}\z")).unwrap());
    if let Some(m)=SLOT.captures(gap){return !m.get(1).map_or("",|m|m.as_str()).eq_ignore_ascii_case(s(&anchor["hint"]))}
    FILLED.is_match(gap)
}
/// Numbers the blanks of passages printed without blank numbers, as counted on the photo in
/// reading order. Without it the model counted only the blanks OCR happened to keep, and "第3空"
/// landed on another blank. Each page is its label and the words read before and after each blank.
pub fn ordinal_note(pages:&[(String,Vec<(String,String)>)])->String{
    let pages=pages.iter().filter(|(_,b)|!b.is_empty()).collect::<Vec<_>>();if pages.is_empty(){return String::new()}
    let mut lines=vec!["\n\n【卷面未印空号：按原图横线从上到下、从左到右数出的空】".to_owned()];
    for(label,blanks)in pages{
        lines.push(format!("{label}这篇共 {} 空，学生说的第几空、第几题都按这个顺序数：",blanks.len()));
        for(i,(before,after))in blanks.iter().enumerate(){
            let before=if before.is_empty(){"（行首）".to_owned()}else{format!("…{before}")};let after=if after.is_empty(){"（行末）".to_owned()}else{format!("{after}…")};
            lines.push(format!("第{}空：{before} ____ {after}",i+1));
        }
    }
    lines.push("空前后的词由原图局部识别，可能夹着学生的手写或缺字。学生说第几空，就讲这里同号的那一空，并引用它所在的原句；识别文字里看得到的空可能不全，不要从识别文字重新数空。".into());
    lines.join("\n")
}
#[cfg(test)]
mod tests{
    use super::ordinal_note;
    #[test]
    fn ordinal_note_numbers_unnumbered_blanks_in_photo_order(){
        let blanks=[("eye-catching installation",""),("of woven bamboo,","intangible cultural heritage"),("cultural heritage crafts","over 20 time-honored brands")].map(|(a,b)|(a.to_owned(),b.to_owned())).to_vec();
        let note=ordinal_note(&[("图片4".into(),blanks)]);
        assert!(note.contains("图片4这篇共 3 空"),"{note}");
        assert!(note.contains("第1空：…eye-catching installation ____ （行末）"),"{note}");
        assert!(note.contains("第3空：…cultural heritage crafts ____ over 20 time-honored brands…"),"{note}");
        assert!(ordinal_note(&[("图片1".into(),vec![])]).is_empty());
    }
}
