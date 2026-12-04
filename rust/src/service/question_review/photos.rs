use super::*;
use crate::{cursor::fingerprint, intake_text};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

const STEM: &str = r"(?i)(?<!\d)(\d{1,2})[.．、]\s*((?:Wh(?:at|en|ere|ich|ose|o|y)|How|According|Based|In which|The underlined)\b[^?\n]{3,165})";
const ROW: &str = r"(?<!\d)(\d{1,2})[.．、]\s*A\s*[.．、, ]\s*([^\n]{2,165})";
const LIST: &str = r"^\s*\d{1,2}(?:\s*[,，、；;]\s*\d{1,2})+\s*[。.]?\s*\z";
const NAMED: &str = r"(?:第\s*(\d{1,2})\s*(?:个(?:题)?|小?题|空)|(?<!\d)(\d{1,2})\s*(?:小?题|个题|个[，,、。？?]|空))";
static STOP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "what which when about from this that author paragraph does have they these following text question article according main idea world solution exists problem their materials would people could should".split_whitespace().collect()
});
pub type Printed = BTreeMap<i64, Vec<(&'static str, String)>>;
fn terms(text: &str) -> HashSet<String> {
    rx("[A-Za-z]{4,}")
        .find_iter(text)
        .flatten()
        .map(|m| m.as_str().to_ascii_lowercase())
        .filter(|s| !STOP.contains(s.as_str()))
        .collect()
}
fn words(text: &str) -> Vec<String> {
    rx("[A-Za-z]+")
        .find_iter(text)
        .flatten()
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect()
}
pub fn printed(text: &str) -> Printed {
    let mut out = Printed::new();
    for m in rx(STEM).captures_iter(text).flatten() {
        let mut stem = m[2].replace('/', " ").trim().to_owned();
        let tail = text[m.get(0).unwrap().end()..]
            .chars()
            .take(100)
            .collect::<String>();
        if let Some(cont) = rx(r"^\n([^\n?]{1,70})\?")
            .captures(&tail)
            .unwrap_or_default()
            && !matched(r"^(?:[A-D][.．、]|\d+[.．、])", cont[1].trim())
        {
            stem.push(' ');
            stem.push_str(cont[1].trim());
        }
        if stem.split_whitespace().count() >= 3 {
            out.entry(m[1].parse().unwrap())
                .or_default()
                .push(("阅读理解", stem))
        }
    }
    let expr = rx(ROW);
    let rows: Vec<_> = expr.captures_iter(text).flatten().collect();
    let table = rows.iter().map(|m| &m[1]).collect::<HashSet<_>>().len() >= 5;
    for m in rows {
        if (table || matched(r"(?<![A-Za-z])B[.．、]", &m[2]))
            && matched(r"(?<![A-Za-z])(?:C|D)[.．、]", &m[2])
        {
            out.entry(m[1].parse().unwrap())
                .or_default()
                .push(("完形填空", m[2].into()));
        }
    }
    out
}
struct Request {
    id: i64,
    words: String,
    nums: BTreeSet<i64>,
    group: Vec<i64>,
}
fn requests(ps: &[Value], catalog: &HashMap<i64, i64>) -> Vec<Request> {
    let mut ordered: Vec<_> = ps
        .iter()
        .filter(|p| p["role"].is_null() || p["role"] == "student")
        .collect();
    ordered.sort_by_key(|p| p["id"].as_i64());
    let mut out = vec![];
    let mut group = vec![];
    for p in ordered {
        let Some(id) = p["id"].as_i64() else { continue };
        if p["kind"] == "image" {
            if let Some(i) = catalog.get(&id) {
                group.push(*i)
            }
            continue;
        }
        if p["kind"] != "text" {
            continue;
        }
        let text = p
            .get("student_text")
            .unwrap_or(&p["text"])
            .as_str()
            .unwrap_or("");
        let mut photos = std::mem::take(&mut group);
        if intake_text::quoted_text(text).unwrap_or(false) {
            continue;
        }
        let mut nums = if matched(LIST, text) {
            numbers(text)
        } else {
            rx(NAMED)
                .captures_iter(text)
                .flatten()
                .filter_map(|m| m.get(1).or(m.get(2)).and_then(|s| s.as_str().parse().ok()))
                .collect()
        };
        if let Ok(done) = intake_text::settled_numbers(text) {
            nums.retain(|n| !done.contains(&(*n as u32)))
        }
        if nums.is_empty() {
            continue;
        }
        let q = if crate::config::truthy(&p["quoted"]) {
            &p["quoted"]
        } else {
            &p["quote"]
        };
        let q = q
            .as_str()
            .map(|v| serde_json::from_str(v).unwrap_or_else(|_| json!({"text":v})))
            .unwrap_or_else(|| q.clone());
        if crate::config::truthy(&q["text"]) || crate::config::truthy(&q["question_id"]) {
            photos.clear()
        }
        out.push(Request {
            id,
            words: text.into(),
            nums,
            group: photos,
        });
    }
    out
}
fn same_print(left: &str, right: &str) -> bool {
    let clean = |s: &str| {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    let (a, b) = (clean(left), clean(right));
    a == b || (a.len().min(b.len()) >= 16 && fingerprint::sequence_ratio(&a, &b, true) >= 0.92)
}
struct Source {
    kind: &'static str,
    title: String,
    photos: BTreeSet<i64>,
    witness: BTreeSet<i64>,
}
struct Catalog<'a> {
    by_image: BTreeMap<i64, &'a Value>,
    prints: HashMap<i64, Printed>,
}
impl Catalog<'_> {
    fn text(&self, img: i64) -> &str {
        self.by_image.get(&img).map_or("", |p| s(p, "text"))
    }
    fn anchors(&self, img: i64, n: i64) -> &[(&'static str, String)] {
        self.prints
            .get(&img)
            .and_then(|p| p.get(&n))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    fn source(&self, n: i64, group: &[i64]) -> Option<Source> {
        let hits: Vec<_> = group
            .iter()
            .flat_map(|i| {
                self.anchors(*i, n)
                    .iter()
                    .map(move |(k, anchor)| (*i, *k, anchor))
            })
            .collect();
        let &(first, kind, anchor) = hits.first()?;
        if hits
            .iter()
            .skip(1)
            .any(|(_, k, a)| *k != kind || !same_print(a, anchor))
        {
            return None;
        }
        let witness: BTreeSet<i64> = hits.iter().map(|h| h.0).collect();
        let mut photos = witness.clone();
        let keys = terms(anchor);
        let text = self.text(first);
        let around = rx(&format!(r"(?<!\d){n}[.．、]"))
            .find(text)
            .ok()
            .flatten()
            .map(|m| {
                let a = text[..m.start()]
                    .char_indices()
                    .rev()
                    .take(900)
                    .last()
                    .map_or(m.start(), |(i, _)| i);
                let b = text[m.end()..]
                    .char_indices()
                    .nth(160)
                    .map_or(text.len(), |(i, _)| m.end() + i);
                &text[a..b]
            })
            .unwrap_or("");
        let related: HashSet<_> = terms(around).into_iter().filter(|w| w.len() >= 5).collect();
        for &i in group {
            if i >= *witness.first()? {
                continue;
            }
            let txt = self.text(i);
            let seen = terms(txt);
            let k = keys.intersection(&seen).count();
            let r = related.intersection(&seen).count();
            if (kind == "阅读理解" && (k >= keys.len().clamp(1, 2) || r >= 5 || (k > 0 && r >= 2)))
                || (kind == "完形填空"
                    && matched("从每题所给|四个选项中选出", txt)
                    && matched(&format!(r"(?<!\d){n}(?!\d)"), txt))
            {
                photos.insert(i);
            }
        }
        let title = if kind == "完形填空" {
            group
                .iter()
                .filter(|i| photos.contains(i))
                .flat_map(|i| self.text(*i).lines())
                .find(|l| rx(r"(?i)\b[a-z]+\b").find_iter(l).count() >= 8 && !matched(ROW, l))
                .map_or("完形填空选项表", str::trim)
        } else {
            anchor
        };
        Some(Source {
            kind,
            title: title.chars().take(115).collect(),
            photos,
            witness,
        })
    }
}
fn overlap(source: &[String], other: &[String]) -> bool {
    let mut symbols = HashMap::<String, char>::new();
    let mut encoded = |w: &str| {
        let next = symbols.len() as u32 + 1;
        let c = char::from_u32(if next >= 0xd800 { next + 0x800 } else { next })
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        *symbols.entry(w.to_owned()).or_insert(c)
    };
    let first: String = source.iter().map(|w| encoded(w)).collect();
    let second: String = other.iter().map(|w| encoded(w)).collect();
    fingerprint::matching_block_sizes(&first, &second, false)
        .into_iter()
        .filter(|&n| n >= 8)
        .sum::<usize>()
        >= 24
}
fn companions(source: &Source, req: &[Request], cat: &Catalog) -> BTreeSet<i64> {
    let titles: Vec<String> = rx(r#"["“]([^"”\n]{10,80})["”]"#)
        .captures_iter(&source.title)
        .flatten()
        .filter(|m| {
            m[1].split_whitespace().count() >= 3
                && rx(r"\b[A-Z][a-z]+").find_iter(&m[1]).count() >= 2
        })
        .map(|m| words(&m[1]).join(" "))
        .collect();
    let mut found = BTreeSet::new();
    if titles.is_empty() {
        return found;
    }
    let texts: Vec<_> = source.witness.iter().map(|i| words(cat.text(*i))).collect();
    for r in req {
        let mut candidates = BTreeSet::new();
        for &i in &r.group {
            if source.witness.contains(&i) {
                continue;
            }
            let lines = cat.text(i).lines().collect::<Vec<_>>();
            for (idx, line) in lines.iter().enumerate() {
                if line.contains('?') || matched(r"(?:^|\s)(?:\d{1,2}|[A-D])[.．、]", line) {
                    continue;
                }
                if titles.iter().any(|t| words(line).join(" ").contains(t)) {
                    if words(&lines[idx.saturating_sub(5)..(idx + 3).min(lines.len())].join(" "))
                        .len()
                        >= 20
                    {
                        candidates.insert(i);
                    }
                    break;
                }
            }
        }
        if !candidates.is_empty()
            && r.group.iter().any(|i| {
                !candidates.contains(i)
                    && (source.witness.contains(i)
                        || texts.iter().any(|t| overlap(t, &words(cat.text(*i)))))
            })
        {
            found.extend(candidates);
        }
    }
    found
}
fn joined(numbers: &BTreeSet<i64>) -> String {
    numbers
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
/// Recover pages of an earlier manual answer that has no saved image plan.
/// Restrict both the printed anchor and passage search to that ticket's original photo burst.
pub(crate) fn quoted_source_pages(
    catalog: &[Value],
    source: &Value,
    number: u32,
) -> Option<(String, Vec<i64>)> {
    let id = source["id"].as_i64()?;
    let own: HashMap<_, _> = catalog
        .iter()
        .filter(|p| p["question_id"] == id && p["kind"] == "image")
        .filter_map(|p| Some((p["id"].as_i64()?, (p["image_number"].as_i64()?, p))))
        .collect();
    let number = i64::from(number);
    let indexes = own.iter().map(|(&id, &(index, _))| (id, index)).collect();
    let original_requests = requests(parts(&source["parts"]), &indexes);
    let mut found = None;
    for burst in parts(&source["parts"]).split(|p| p["kind"] != "image" || p["question_id"] != id) {
        let by_image: BTreeMap<_, _> = burst
            .iter()
            .filter_map(|p| own.get(&p["id"].as_i64()?).copied())
            .collect();
        if by_image.is_empty() {
            continue;
        }
        let group = by_image.keys().copied().collect::<Vec<_>>();
        let cat = Catalog {
            prints: by_image
                .iter()
                .map(|(&i, p)| (i, printed(s(p, "text"))))
                .collect(),
            by_image,
        };
        let count = group
            .iter()
            .filter(|i| {
                cat.anchors(**i, number)
                    .iter()
                    .any(|(kind, _)| *kind == "阅读理解")
            })
            .count();
        if count == 0 {
            continue;
        }
        if count != 1 || found.is_some() {
            return None;
        }
        let src = cat.source(number, &group)?;
        if src.kind != "阅读理解" {
            return None;
        }
        // The student's original request can identify a companion page even if its OCR is empty.
        let identified_burst = original_requests
            .iter()
            .any(|r| r.nums.len() == 1 && r.nums.contains(&number) && r.group == group);
        let photos = if identified_burst {
            group
        } else {
            src.photos.into_iter().collect()
        };
        found = Some((src.title, photos));
    }
    found
}
pub fn bind_photo_requests(
    question: &Value,
    tasks: &[Value],
    missing: &mut Vec<Value>,
) -> Vec<Value> {
    let catalog: HashMap<_, _> = parts(&question["image_catalog"])
        .iter()
        .filter_map(|p| {
            Some((
                p["id"].as_i64().filter(|i| *i != 0)?,
                p["image_number"].as_i64().filter(|i| *i != 0)?,
            ))
        })
        .collect();
    let requests = requests(parts(&question["parts"]), &catalog);
    if requests.iter().filter(|r| !r.group.is_empty()).count() < 2 {
        return tasks.to_vec();
    }
    let by_image: BTreeMap<_, _> = parts(&question["image_catalog"])
        .iter()
        .filter(|p| catalog.contains_key(&p["id"].as_i64().unwrap_or(0)))
        .filter_map(|p| Some((p["image_number"].as_i64()?, p)))
        .collect();
    let cat = Catalog {
        prints: by_image
            .iter()
            .map(|(&i, p)| (i, printed(s(p, "text"))))
            .collect(),
        by_image,
    };
    let mut out = tasks.to_vec();
    let mut uncertain = BTreeSet::new();
    let mut by_number: HashMap<i64, Vec<(&str, BTreeSet<i64>)>> = HashMap::new();
    let mut added: Vec<(&str, BTreeSet<i64>, usize)> = vec![];
    let mut covered: HashMap<usize, BTreeSet<i64>> = HashMap::new();
    let mut sources: HashMap<usize, BTreeSet<i64>> = HashMap::new();
    let mut order = HashMap::new();
    for r in &requests {
        for &n in &r.nums {
            let Some(src) = cat.source(n, &r.group) else {
                uncertain.insert(n);
                continue;
            };
            by_number
                .entry(n)
                .or_default()
                .push((src.kind, src.witness.clone()));
            let mut best = None;
            let mut best_score = (0., 0);
            let label_words = terms(&src.title);
            for (i, t) in out.iter().enumerate() {
                if t["type"] != src.kind {
                    continue;
                }
                let imgs = ns(&t["images"]);
                let common = src.witness.intersection(&imgs).count();
                let target = s(t, "targets");
                if common == 0 || !(numbers(target).contains(&n) || target.contains("全部")) {
                    continue;
                }
                let score = (
                    common as f64 / parts(&t["images"]).len().max(1) as f64,
                    terms(s(t, "material")).intersection(&label_words).count(),
                );
                if best.is_none() || score > best_score {
                    best = Some(i);
                    best_score = score;
                }
            }
            let home = best
                .or_else(|| {
                    added
                        .iter()
                        .find(|(k, w, _)| *k == src.kind && w == &src.witness)
                        .map(|t| t.2)
                })
                .or_else(|| {
                    let first = cat.anchors(*src.witness.first()?, n);
                    out.iter().position(|t| {
                        t["type"] == src.kind
                            && numbers(s(t, "targets")).contains(&n)
                            && ns(&t["images"]).iter().any(|i| {
                                cat.anchors(*i, n).iter().any(|(k, a)| {
                                    first.iter().any(|(typ, b)| k == typ && same_print(a, b))
                                })
                            })
                    })
                });
            let id = match home {
                Some(idx) => {
                    let mut prev = numbers(s(&out[idx], "targets"));
                    if !prev.is_empty() {
                        prev.insert(n);
                        out[idx]["targets"] = json!(joined(&prev));
                    }
                    idx
                }
                None => {
                    let idx = out.len();
                    out.push(json!({"type":src.kind,"material":src.title,"targets":n.to_string(),"images":src.photos,"focus":if matched(LIST,&r.words){String::new()}else{r.words.trim().chars().take(300).collect()}}));
                    added.push((src.kind, src.witness.clone(), idx));
                    idx
                }
            };
            if src.kind == "阅读理解" {
                let earlier = companions(&src, &requests, &cat);
                if !earlier.is_empty() {
                    let mut imgs: Vec<_> = earlier.iter().copied().collect();
                    imgs.extend(
                        parts(&out[id]["images"])
                            .iter()
                            .filter_map(Value::as_i64)
                            .filter(|i| !earlier.contains(i)),
                    );
                    out[id]["images"] = json!(imgs);
                }
            }
            covered.entry(id).or_default().insert(n);
            sources.entry(id).or_default().insert(r.id);
            order.entry(id).or_insert(r.id);
        }
    }
    added.sort_by_key(|a| order[&a.2]);
    for (_, _, idx) in &added {
        let mut m = out[*idx].clone();
        m["request_ids"] = json!(sources[idx]);
        missing.push(m)
    }
    if crate::config::truthy(&question["reading"]["find_wrong"])
        || parts(&question["parts"]).iter().any(|p| {
            p["kind"] == "text"
                && matched(
                    "所有|全部|整篇|整套|错题|做错的|标记的",
                    p.get("student_text")
                        .unwrap_or(&p["text"])
                        .as_str()
                        .unwrap_or(""),
                )
        })
    {
        return out;
    }
    let mut result = vec![];
    for (idx, mut t) in out.into_iter().enumerate() {
        let nums = numbers(s(&t, "targets"));
        let imgs = ns(&t["images"]);
        let remove: BTreeSet<_> = nums
            .iter()
            .copied()
            .filter(|n| {
                by_number.contains_key(n)
                    && !uncertain.contains(n)
                    && !covered.get(&idx).is_some_and(|v| v.contains(n))
                    && matches!(s(&t, "type"), "阅读理解" | "完形填空")
                    && !imgs.is_empty()
                    && !by_number[n]
                        .iter()
                        .any(|(k, w)| t["type"] == *k && !imgs.is_disjoint(w))
            })
            .collect();
        if !remove.is_empty() {
            let keep = nums.difference(&remove).copied().collect::<BTreeSet<_>>();
            if keep.is_empty() {
                continue;
            }
            t["targets"] = json!(joined(&keep));
        }
        let pos = order.get(&idx).copied().unwrap_or_else(|| {
            imgs.iter()
                .filter_map(|i| cat.by_image.get(i))
                .filter(|p| p["question_id"] == question["id"])
                .filter_map(|p| p["id"].as_i64())
                .max()
                .unwrap_or(0)
        });
        result.push((pos, t));
    }
    if !added.is_empty() {
        result.sort_by_key(|v| v.0)
    }
    if result.is_empty() {
        tasks.to_vec()
    } else {
        result.into_iter().map(|(_, t)| t).collect()
    }
}
