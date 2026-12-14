//! Recover a local run of blanks when a distant column is out of order or
//! option labels are struck through. Only the selected photographs supply words.
use super::*;
use unicode_normalization::UnicodeNormalization;

const HEADING: &str =
    r"(?i)参考答案|答案解析|答案汇总|【答案】|^\s*答案\s*[:：]|\b(?:answer key|correct answers?)\b";
const ROW: &str = r#"^\s*[(). '"’AXBCD×✔√]{0,6}\s*(\d{1,3})\s*[.、)]*\s*(.*)$"#;

struct TableRow {
    number: u32,
    cells: Value,
}

struct Photo {
    table: Vec<TableRow>,
    prose: Vec<Block>,
}

struct Block {
    source: String,
    marks: Vec<Blank>,
}

// Missing labels never supply words. In a damaged row each of the four cells
// must occupy exactly one word, and every surviving label must agree with its slot.
fn read_cells(raw:&str)->Value{
    let full=options(&json!(raw));
    if truthy(&full){return full}
    let mut cells=json!({});
    let mut slot=0;
    let mut labels=0;
    let mut pending=false;
    let mut end=0;
    let tokens=rx(&format!(r"(?:{LABEL})|(?:{WORD})"));
    for m in tokens.captures_iter(raw).flatten(){
        let token=m.get(0).unwrap();
        let gap=&raw[end..token.start()];
        if gap.chars().any(|c|!c.is_whitespace()&&!matches!(c,'.'|'、')){return Value::Null}
        end=token.end();
        if let Some(letter)=m.get(1){
            if pending || usize::from(letter.as_str().as_bytes()[0]-b'A')!=slot{return Value::Null}
            pending=true;
            labels+=1;
            continue;
        }
        // A single ordinary space between two words can be a phrasal verb.
        // It is not a missing option label. Require visible column separation.
        if slot>0 && !pending && !yes(r"[.、\t]|\s{2}",gap){return Value::Null}
        let Some(label)=["A","B","C","D"].get(slot)else{return Value::Null};
        if token.as_str().len()<2{return Value::Null}
        cells[*label]=token.as_str().into();
        slot+=1;
        pending=false;
    }
    if slot!=4 || pending || !(2..=3).contains(&labels) || !raw[end..].trim().is_empty(){return Value::Null}
    options(&cells)
}

fn photo(raw: &str) -> Photo {
    let row = rx(ROW);
    let label = rx(LABEL);
    let mut raw_table = Vec::<(u32,String)>::new();
    let mut body = String::new();
    let mut text = String::new();
    let mut prose = Vec::new();
    for line in raw.lines() {
        text.clear();
        text.extend(line.nfkc());
        if yes(HEADING, &text) {
            break;
        }
        if let Some(m) = row.captures(&text).ok().flatten()
            && label.find_iter(&m[2]).flatten().take(2).count() == 2
            && let Ok(number) = m[1].parse()
        {
            raw_table.push((number,m[2].trim().to_owned()));
            continue;
        }
        if let Some((_,previous))=raw_table.last_mut() {
            if yes(r"^\s*[B-D]\s*[.、]",&text){
                previous.push(' ');
                previous.push_str(text.trim());
            }
            continue;
        }
        let line = rx(r"[(][\u3400-\u9fff]{1,12}[)]").replace_all(&text, "");
        if line.trim().is_empty() || yes(r"[\u3400-\u9fff]", &line) || yes(LABEL, &line) {
            if !body.is_empty() {
                prose.push(std::mem::take(&mut body));
            }
            continue;
        }
        if !body.is_empty() {
            body.push(' ')
        }
        body.push_str(line.trim());
    }
    if !body.is_empty() {
        prose.push(body);
    }
    let table=raw_table.into_iter().map(|(number,line)|TableRow{number,cells:read_cells(&line)}).collect();
    let prose=prose.into_iter().map(|source|Block{marks:blanks(&source),source}).collect();
    Photo { table, prose }
}

#[derive(Clone, Copy)]
struct Blank {
    number: u32,
    start: usize,
    end: usize,
}

fn blanks(block: &str) -> Vec<Blank> {
    let ordinary = rx(
        r"(?i)^(?:[,.:]\d|-year|s\b|st\b|nd\b|rd\b|th\b|\s+(?:countries|years|months|people|hours)\b)",
    );
    rx(r"(?<!\d)_*(\d{1,3})_*(?!\d)")
        .captures_iter(block)
        .flatten()
        .filter_map(|m| {
            let at = m.get(0)?;
            let number = m[1].parse().ok()?;
            let rest = &block[at.end()..];
            if number == 0 || ordinary.is_match(rest).unwrap_or(false) {
                return None;
            }
            Some(Blank {
                number,
                start: at.start(),
                end: at.end(),
            })
        })
        .collect()
}

fn consecutive(block: &str, a: Blank, b: Blank) -> bool {
    a.number + 1 == b.number && (9..500).contains(&block[a.start..b.start].chars().count())
}

fn excerpt(block: &str, marks: &[Blank], i: usize) -> Option<(String, String)> {
    let mut first = i;
    let mut last = i;
    while first > 0 && consecutive(block, marks[first - 1], marks[first]) {
        first -= 1;
    }
    while last + 1 < marks.len() && consecutive(block, marks[last], marks[last + 1]) {
        last += 1;
    }
    if last - first < 2 {
        return None;
    }
    // A misordered column elsewhere may not authorize an edge blank.
    if (first > 0 && i == first) || (last + 1 < marks.len() && i == last) {
        return None;
    }
    let mut start = if first == 0 { 0 } else { marks[first - 1].end };
    let end = marks.get(last + 1).map_or(block.len(), |m| m.start);
    let mut masked = String::new();
    for (j, m) in marks[first..=last].iter().enumerate() {
        masked.push_str(&block[start..m.start]);
        masked.push_str(if first + j == i { " ____ " } else { " … " });
        start = m.end;
    }
    masked.push_str(&block[start..end]);
    let line = masked.split_whitespace().collect::<Vec<_>>().join(" ");
    let parts = sentences(&line);
    let at = parts.iter().position(|s| s.contains("____"))?;
    let stem = parts[at];
    if line.matches("____").count() != 1
        // A short sentence still has two neighbouring blank numbers, a
        // unique four-column row and a longer continuous passage.
        || words(WORD, stem).len() < 4
        || stem.chars().count() > 440
    {
        return None;
    }
    let mut begin = at.saturating_sub(4);
    let mut finish = (at + 7).min(parts.len());
    let mut passage = parts[begin..finish].join(" ");
    while passage.chars().count() > 1200 && (begin < at || finish > at + 1) {
        if at - begin >= finish - at {
            begin += 1;
        } else {
            finish -= 1;
        }
        passage = parts[begin..finish].join(" ");
    }
    (words(WORD, &passage).len() >= 14).then(|| (stem.to_owned(), passage))
}

fn record_for<'a>(q: &'a Value, p: &'a Value) -> impl Iterator<Item = &'a Value> {
    list(&q["grading"]["images"]).iter().filter(move |r| {
        r["status"] == "GRADED"
            && if !r["message_id"].is_null() && !p["id"].is_null() {
                p["id"] == r["message_id"]
            } else {
                r["image"] == p["image_number"]
            }
    })
}

// A grading pass can corroborate or contradict the typed row. It can never
// introduce an option absent on the image, nor can a marked answer choose it.
fn agrees(q: &Value, p: &Value, n: &str, cells: &Value) -> bool {
    let mut matches = 0;
    for r in record_for(q, p) {
        let sections = list(&r["materials"])
            .iter()
            .filter(|m| m["type"] == "完形填空")
            .collect::<Vec<_>>();
        if sections.len() > 1 {
            return false;
        }
        for section in sections {
            for item in list(&section["items"])
                .iter()
                .filter(|i| string_number(&i["number"]) == n)
            {
                matches += 1;
                let printed = format!("{} {}", s(item, "before"), s(item, "after"));
                for other in [options(&item["options"]), options(&json!(printed))] {
                    if truthy(&other)
                        && ["A", "B", "C", "D"]
                            .iter()
                            .any(|l| !s(&other, l).eq_ignore_ascii_case(s(cells, l)))
                    {
                        return false;
                    }
                }
            }
        }
    }
    matches <= 1
}

// Only explicit identities are comparable. A generic heading on the first
// page and a description of the continuation are not two different titles.
fn incompatible(q:&Value,photos:&[&Value])->bool{
    if photos.len()<2{return false}
    let mut labels=BTreeSet::new();
    let mut ids=BTreeMap::<&str,BTreeSet<String>>::new();
    let section=rx(r"(?i)(?:第\s*([一二三四五六七八九十\d]+)\s*篇|(?:passage|cloze|text|完形填空)\s*[:：]?\s*([a-z0-9]{1,3})\b)");
    for &p in photos{
        if let Some(row)=p["question_id"].as_i64(){ids.entry("question_id").or_default().insert(row.to_string());}
        let mats=record_for(q,p).flat_map(|r|list(&r["materials"])).filter(|m|m["type"]=="完形填空").collect::<Vec<_>>();
        if mats.len()>1{return true}
        for m in [p].into_iter().chain(mats){
            for key in ["paper_id","article_id","batch_id","section_id"]{
                if truthy(&m[key]){ids.entry(key).or_default().insert(m[key].to_string());}
            }
            for title in [s(m,"material"),s(m,"title")]{
                if let Some(c)=section.captures(title).ok().flatten()
                    && let Some(k)=c.get(1).or_else(||c.get(2)){
                    labels.insert(k.as_str().to_ascii_lowercase());
                }
            }
        }
    }
    labels.len()>1 || ids.values().any(|v|v.len()>1)
}

pub(super) fn separate(q:&Value,t:&Value,photos:&[&Value],wanted:&BTreeSet<String>,search:bool)->Result<Option<Value>>{
    if set(&t["images"]).len()<2 || !incompatible(q,photos){return Ok(None)}
    // Keep complete evidence on each page, including the original parser.
    // Never pool a passage from one exercise with another exercise's options.
    let mut found=json!({});
    let mut duplicates=BTreeSet::new();
    for p in photos{
        let mut task=t.clone();
        task["images"]=json!([p["image_number"]]);
        task["items"]=Value::Null;
        let local=cloze_items(q,&task,wanted,search)?;
        for (n,item) in local.as_object().into_iter().flatten(){
            if found.get(n).is_some(){duplicates.insert(n.clone());}
            found[n]=item.clone();
        }
    }
    found.as_object_mut().unwrap().retain(|n,_|!duplicates.contains(n));
    Ok(Some(found))
}

fn paired(photos: &[Photo], n: u32) -> Option<(usize, usize, Value, (String, String))> {
    let mut tables = photos.iter().enumerate().flat_map(|(idx, p)| {
        p.table
            .iter()
            .filter(move |r| r.number == n)
            .map(move |r| (idx, r))
    });
    let (table, row) = tables.next()?;
    if tables.next().is_some() || !truthy(&row.cells) {
        return None;
    }
    let mut occurrences = photos.iter().enumerate().flat_map(|(idx, p)| {
        p.prose.iter().filter_map(move |part| {
            let marks = &part.marks;
            let i = marks.iter().position(|b| b.number == n)?;
            Some((idx, part.source.as_str(), marks, i))
        })
    });
    let (body, part, marks, i) = occurrences.next()?;
    if occurrences.next().is_some() || marks[i + 1..].iter().any(|m| m.number == n) {
        return None;
    }
    // Match the target and two neighbours in the same order in both sources.
    let rows = &photos[table].table;
    let aligned = marks.windows(3).any(|w| {
        if !w.iter().any(|b| b.number == n)
            || !consecutive(part, w[0], w[1])
            || !consecutive(part, w[1], w[2])
        {
            return false;
        }
        rows.windows(3)
            .any(|r| r.iter().zip(w).all(|(a, b)| a.number == b.number))
    });
    if !aligned {
        return None;
    }
    Some((body, table, row.cells.clone(), excerpt(part, marks, i)?))
}

pub(super) fn supplement(
    q: &Value,
    selected: &[&Value],
    wanted: &BTreeSet<String>,
    banks: &mut BTreeMap<String, Vec<Value>>,
    contexts: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    if selected.is_empty() || wanted.is_empty() {
        return;
    }
    let photos = selected
        .iter()
        .map(|p| photo(s(p, "text")))
        .collect::<Vec<_>>();
    if photos.iter().all(|p| p.table.len() < 3) {
        return;
    }
    for n in wanted {
        let Ok(number) = n.parse() else { continue };
        let Some((body, table, cells, context)) = paired(&photos, number) else {
            continue;
        };
        let (a, b) = (selected[body], selected[table]);
        if body != table
            && (a["question_id"].as_i64().is_none()
                || a["question_id"] != b["question_id"]
                || a["image_number"] == b["image_number"]
                || (!a["id"].is_null() && a["id"] == b["id"]))
        {
            continue;
        }
        if !agrees(q, b, n, &cells) || body != table && !agrees(q, a, n, &cells) {
            continue;
        }
        banks.entry(n.clone()).or_default().push(cells);
        contexts.entry(n.clone()).or_default().push(context);
    }
}

#[cfg(test)]
mod tests;
