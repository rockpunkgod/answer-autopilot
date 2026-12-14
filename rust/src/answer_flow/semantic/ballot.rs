//! Keep the proposed answer out of the independent read and invert label rotation before judging.
use super::*;
use crate::completion::wire_json;
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
#[path = "../../../shared/sequence.rs"]
mod sequence;
fn terms(s: &str) -> Vec<String> {
    words(r"[A-Za-z]+(?:['’][A-Za-z]+)?", s)
        .into_iter()
        .map(|s| s.replace('’', "'"))
        .collect()
}
fn lines(text: &str) -> Vec<String> {
    rx(r"(?<=[.!?])\s+|\n+|\[…\]")
        .split(text)
        .flatten()
        .map(|l| l.trim_matches([' ', '\t', '\r', ',', ';']))
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}
pub struct Ballot {
    pub request: Value,
    pub single: bool,
    labels: Value,
}
pub fn prepare(items: &Value, model: &str, rotate: bool) -> Result<Ballot> {
    let mut passages = Vec::<String>::new();
    let mut questions = Vec::new();
    let mut labels = json!({});
    for (n, it) in entries(items) {
        let p = s(it, "passage");
        let id = match passages.iter().position(|old| old == p) {
            Some(i) => i + 1,
            None => {
                passages.push(p.into());
                passages.len()
            }
        };
        let opts = it["options"].as_object().ok_or("本卷没有可读的备选项")?;
        let mut keys = opts.keys().cloned().collect::<Vec<_>>();
        keys.sort();
        let mut order = keys.clone();
        if rotate && !order.is_empty() {
            order.rotate_left(1);
        }
        let mut options = json!({});
        labels[n] = json!({});
        for (k, v) in keys.iter().zip(order) {
            labels[n][k] = v.clone().into();
            options[k] = opts[&v].clone();
        }
        let mut q=json!({"id":n,"passage":id,"stem":it["stem"],"options":options});
        if let Some(focus) = evidence::change_focus(it) {
            q["check"] = focus.into();
        }
        questions.push(q);
    }
    let first = questions.first().ok_or("本次复核缺少题目")?;
    let bank = &first["options"];
    let single = questions.len() == 1
        && bank
            .as_object()
            .is_some_and(|o| o.len() == 7 && ('A'..='G').all(|c| o.contains_key(&c.to_string())))
        && passages[0].contains("____");
    let text = if single {
        let opts = entries(bank)
            .map(|(k, v)| format!("{k}. {}", v.as_str().unwrap_or("")))
            .collect::<Vec<_>>();
        format!(
            "【横线附近】\n{}\n\n【待选句】\n{}",
            passages[0],
            opts.join("\n")
        )
    } else {
        let indexed = passages
            .iter()
            .map(|p| {
                lines(p)
                    .into_iter()
                    .enumerate()
                    .map(|(i, l)| format!("[{}] {l}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>();
        wire_json(&json!({"passages":indexed,"questions":questions}))
    };
    let rules = &RULES["semantic_review"];
    let mut guide = rules[if single { "GAP_GUIDE" } else { "GUIDE" }].clone();
    let mut schema = rules[if single { "GAP_SCHEMA" } else { "SCHEMA" }].clone();
    if questions.iter().any(|q|q.get("check").is_some()) {
        guide = format!("{}\n{}", s(rules, "GUIDE"), s(rules, "CLOZE_CHANGE")).into();
        let item=&mut schema["properties"]["items"]["items"];
        if let Some(props)=item["properties"].as_object_mut() && let Some(choice)=props.shift_remove("choice") {
            props.insert("choice".to_owned(),choice);
        }
    }
    Ok(Ballot {
        request: json!({"model":model,"stream":false,"think":false,"format":schema,"options":{"temperature":0,"num_ctx":if single{4096}else{8192},"num_predict":if single{450}else{1500}},"messages":[{"role":"system","content":guide},{"role":"user","content":text}],"keep_alive":"60s"}),
        single,
        labels,
    })
}
impl Ballot {
    fn rows(
        &self,
        local: &impl LocalModel,
        endpoint: &str,
        timeout: Duration,
        left: Duration,
    ) -> Result<Vec<Value>> {
        // A successful blind reading is reusable only for the same model, server and complete request.
        type Cache = VecDeque<(String, Vec<Value>)>;
        static READS: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
        use sha2::{Digest, Sha256};
        let key = format!(
            "{:x}",
            Sha256::digest(wire_json(&json!([
                endpoint,
                timeout.as_millis(),
                self.request
            ])))
        );
        {
            let mut cache = READS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = cache.iter().position(|r| r.0 == key) {
                let hit = cache.remove(i).unwrap();
                let rows = hit.1.clone();
                cache.push_back(hit);
                return Ok(rows);
            }
        }
        let reply = local.chat(&self.request, Some(timeout), Some(left))?;
        if !truthy(&reply["done"]) || reply["done_reason"] == "length" {
            return Err("本地复核输出不完整".into());
        }
        let parsed: Value = serde_json::from_str(s(&reply["message"], "content"))
            .map_err(|_| "本地复核结果格式异常")?;
        let rows = if self.single && parsed.is_object() {
            vec![parsed]
        } else {
            parsed["items"]
                .as_array()
                .ok_or("本地复核结果格式异常")?
                .clone()
        };
        let mut cache = READS.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 64 {
            cache.pop_front();
        }
        cache.push_back((key, rows.clone()));
        Ok(rows)
    }
    pub fn findings(&self, items: &Value, rows: &[Value]) -> Value {
        let mut found = json!({});
        let mut seen = HashSet::new();
        for row in rows.iter().filter(|v| v.is_object()) {
            let n = if self.single {
                entries(items)
                    .next()
                    .map(|(n, _)| n.clone())
                    .unwrap_or_default()
            } else {
                evidence::string_number(&row["id"])
            };
            let Some(item) = items.get(&n) else { continue };
            if !seen.insert(n.clone()) {
                found.as_object_mut().unwrap().shift_remove(&n);
                continue;
            }
            let label = s(row, "choice").trim().to_ascii_uppercase();
            let Some(letter) = self.labels[&n].get(&label).and_then(Value::as_str) else {
                continue;
            };
            let quote = s(row, "quote").trim_matches([' ', '"', '“', '”']);
            let reason = s(row, "reason").trim();
            let q = terms(quote);
            if reason.is_empty() || !(4..=48).contains(&q.len()) {
                continue;
            }
            let p = s(item, "passage");
            let mut literal = evidence::printed_quote(p, quote);
            if literal.is_empty() {
                let parts = lines(p);
                let Some(line) = row["line"]
                    .as_u64()
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| parts.get(i as usize))
                else {
                    continue;
                };
                let actual = terms(line);
                let matcher = sequence::Matcher::from_parts(
                    q.iter().map(String::as_str).collect(),
                    actual.iter().map(String::as_str).collect(),
                    false,
                );
                let (i, _, n) = matcher.longest(0, q.len(), 0, actual.len());
                let shared = &q[i..i + n];
                if n < 4
                    || n * 2 < q.len().min(actual.len())
                    || shared
                        .iter()
                        .filter(|w| w.len() >= 4)
                        .collect::<HashSet<_>>()
                        .len()
                        < 2
                {
                    continue;
                }
                literal = evidence::printed_quote(line, &shared.join(" "));
                if literal.is_empty() {
                    continue;
                }
            }
            found[n] = json!({"letter":letter,"quote":literal.chars().take(500).collect::<String>(),"reason":reason.chars().take(480).collect::<String>()});
        }
        found
    }
}
pub(super) fn read(
    local: &impl LocalModel,
    st: &Settings,
    items: &Value,
    rotate: bool,
    expires: Instant,
) -> Result<Value> {
    let vote = prepare(items, local.model(), rotate)?;
    let left = expires.saturating_duration_since(Instant::now());
    if left < Duration::from_secs(1) {
        return Err("本地复核达到本篇时间预算".into());
    }
    let timeout = st.values["local_model_timeout"].as_u64().unwrap_or(30);
    let timeout = if left.as_secs_f64() + 1. < timeout as f64 {
        timeout.min(left.as_secs()).max(1)
    } else {
        timeout
    };
    Ok(vote.findings(
        items,
        &vote.rows(
            local,
            st.values["local_model_url"].as_str().unwrap_or(""),
            Duration::from_secs(timeout),
            left,
        )?,
    ))
}
