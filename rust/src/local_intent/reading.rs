use super::*;
use serde_json::Map;

const GUIDE: &str = include_str!("../../resources/intent/read_guide.txt");
const DRAFT: &str = include_str!("../../resources/intent/draft_or_exercise.txt");
const UNDERSTOOD: &str = include_str!("../../resources/intent/understood.txt");
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[。！？!?；;\n]").unwrap());
static LANGUAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"语法|时态|措辞|拼写|搭配").unwrap());
static CONTRAST: LazyLock<Regex> = LazyLock::new(|| Regex::new("但是|不过|可是|然而").unwrap());
static KNOWN: LazyLock<Regex> = LazyLock::new(|| Regex::new("懂|明白|理解|会了|不用讲").unwrap());
static PASSAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Da-d]\s*篇|[Pp]assage\s+[A-Da-d]\b").unwrap());
static ESSAY_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"作文|写作|习作|应用文|续写|范文|素材|语料|好词|好句|词块|句型|批改|润色|评分|打分|我写的|自己写").unwrap()
});
/// The first pass sees only the student's words and the photo count, so it may
/// read "讲一下这篇" as an essay (AA-171, ticket 761). Withdraw that flag only
/// when the words never mention writing and every photo is a printed exercise
/// page without a writing heading. An unread photo keeps the flag.
fn printed_exercises_only(current: &[&Value], words: &str) -> bool {
    let photos: Vec<_> = current.iter().filter(|p| p["kind"] == "image").collect();
    !photos.is_empty()
        && !ESSAY_WORDS.is_match(words)
        && photos.iter().all(|p| {
            let text = s(&p["text"]);
            crate::worker::marking::objective_override(text)
                && !crate::worker::reading::WRITING.is_match(text)
        })
}
const FLAGS: [&str; 5] = [
    "find_wrong",
    "writing",
    "knows_result",
    "ack_only",
    "asks_meaning",
];
const ROLES: [&str; 3] = ["writing", "grammar", "refers_to_example"];
static STATED_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:正确)?答案(?:应该|应)?(?:是|为|选)\s*[A-Ga-g](?:[^A-Za-z]|$)|(?:应该|应)选\s*[A-Ga-g](?:[^A-Za-z]|$)|选\s*[A-Ga-g]\s*才(?:对|是对的)").unwrap()
});
static DECLINED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"不用(?:再)?(?:讲|解释|看)|(?:已经|我|都)+(?:懂|会|明白)了|没问题了").unwrap()
});
/// A number the student pairs with the correct option in the same clause ("47这题正确答案是A")
/// asks for that answer to be explained, or disputes the one already given; it is not skipped
/// unless the student says that question is understood (AA-049, ticket 471).
fn stated_keys(messages: &[&str], settled: &BTreeSet<u32>) -> Result<BTreeSet<u32>, String> {
    let mut keyed = BTreeSet::new();
    let sentences = messages
        .iter()
        .flat_map(|m| m.split(['。', '！', '？', '!', '?', '；', ';', '\n']));
    for sentence in sentences {
        let mut last = BTreeSet::new();
        for clause in sentence.split(['，', ',']) {
            let found = numbers(clause)?;
            if DECLINED.is_match(clause) {
                // "47答案是A，这题不用讲了": a decline without its own number takes back the
                // clause just before it.
                if found.is_empty() {
                    keyed.retain(|n| !last.contains(n));
                }
                last.clear();
            } else if STATED_KEY.is_match(clause) {
                keyed.extend(found.iter().copied());
                last = found;
            }
        }
    }
    keyed.retain(|n| !settled.contains(n));
    Ok(keyed)
}
fn explain_stated(out: &mut Value, keyed: &BTreeSet<u32>) {
    if keyed.is_empty() {
        return;
    }
    let read = |key: &str| -> BTreeSet<u32> {
        items(&out[key])
            .iter()
            .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect()
    };
    let mut explain = read("explain");
    explain.extend(keyed);
    let skip: BTreeSet<u32> = read("skip").difference(keyed).copied().collect();
    out["explain"] = json!(explain);
    out["skip"] = json!(skip);
    out["material_study_only"] = false.into();
    if let Some(scoped) = out
        .get_mut("scoped_skip")
        .and_then(|v| v.get_mut("numbers"))
        .and_then(Value::as_array_mut)
    {
        scoped.retain(|v| {
            !v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .is_some_and(|n| keyed.contains(&n))
        });
        if scoped.is_empty()
            && let Some(o) = out.as_object_mut()
        {
            o.remove("scoped_skip");
        }
    }
}
fn fields(names: &[&str]) -> Map<String, Value> {
    names
        .iter()
        .map(|k| (k.to_string(), json!({"type":"boolean"})))
        .collect()
}
fn scope(model: &impl LocalModel, guide: &str, text: &str, labels: [&str; 3]) -> Option<String> {
    let schema = properties(json!({"label":{"type":"string","enum":labels}}));
    let mut body = message(model.model(), guide, &Value::Null, schema, 4096, 48);
    body["messages"][1]["content"] = text.into();
    let outcome = model
        .chat(
            &body,
            Some(Duration::from_secs(30)),
            Some(Duration::from_secs(30)),
        )
        .and_then(|response| {
            if !truthy(&response["done"]) {
                return Ok(None);
            }
            let inner: Value = serde_json::from_str(s(&response["message"]["content"]))
                .map_err(|e| e.to_string())?;
            Ok(inner["label"].as_str().map(str::to_owned))
        });
    match outcome {
        Ok(label) => label,
        Err(_) => {
            eprintln!("本地提问范围复核未完成，沿用首次解析");
            None
        }
    }
}
fn excerpts(parts: &[&Value], words: &str, candidates: &BTreeSet<u32>) -> Vec<String> {
    if !candidates.is_empty() || !LANGUAGE.is_match(words) {
        return vec![];
    }
    let samples: Vec<_> = parts
        .iter()
        .filter(|p| p["kind"] == "image")
        .map(|p| s(&p["text"]).trim())
        .collect();
    if samples.is_empty() || samples.contains(&"") {
        return vec![];
    }
    let limit = 360.min(1080 / samples.len());
    let tail = 100.min(limit / 3);
    samples
        .iter()
        .map(|s| {
            if s.chars().count() <= limit {
                s.to_string()
            } else {
                format!("{} … {}", slice(s, limit - tail), last(s, tail))
            }
        })
        .collect()
}
fn understood<'a>(parts: &[&'a str]) -> Result<(BTreeSet<u32>, &'a str), String> {
    for (i, part) in parts.iter().enumerate() {
        if let Some(split) = CONTRAST.find(part) {
            let opening = &part[..split.start()];
            if !KNOWN.is_match(opening) {
                continue;
            }
            let mut rest = parts.to_vec();
            rest[i] = &part[split.end()..];
            let elsewhere = numbers(&rest.join(" "))?;
            let agreed = numbers(opening)?
                .difference(&elsewhere)
                .copied()
                .collect::<BTreeSet<_>>();
            if !agreed.is_empty() {
                return Ok((agreed, opening));
            }
        }
    }
    Ok((BTreeSet::new(), ""))
}
pub fn read_request(
    q: &Value,
    model: &impl LocalModel,
    previous: &Value,
    pending: &BTreeSet<u32>,
    teacher_asked: Option<&str>,
) -> Result<Value, String> {
    let current: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| p["role"] != "context")
        .collect();
    let mut word_parts = Vec::new();
    for p in &current {
        if p["kind"] == "text" && !is_quote(p)? {
            word_parts.push(own(p));
        }
    }
    let words = word_parts.join(" ");
    let words = words.trim();
    if words.is_empty() {
        return Ok(Value::Null);
    }
    let candidates = numbers(words)?;
    let sentences = SENTENCE
        .split(words)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Ok((s, numbers(s)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let said = candidates
        .iter()
        .map(|n| {
            let phrases = sentences
                .iter()
                .filter(|(_, ns)| ns.contains(n))
                .map(|(text, _)| slice(text, 120))
                .collect::<Vec<_>>()
                .join("；");
            json!({"n":n,"said":slice(&phrases,240)})
        })
        .collect::<Vec<_>>();
    let photos = current
        .iter()
        .filter(|p| p["kind"] == "image" && !crate::intake_text::sticker_image(p))
        .count();
    let mut data = json!({"student_words":slice(words,1500),"numbers":said,"image_count":photos});
    let samples = excerpts(&current, words, &candidates);
    let (settled, clause) = understood(&word_parts)?;
    let quoted = photos == 0 && current.iter().any(|p| truthy(&p["quoted"]));
    if quoted {
        let parts = current
            .iter()
            .filter(|p| p["kind"] == "text" && truthy(&p["id"]))
            .map(|p| {
                (
                    p["id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| p["id"].to_string()),
                    json!(slice(own(p), 300)),
                )
            })
            .collect::<Map<_, _>>();
        data["parts"] = parts.into();
    }
    if !pending.is_empty() {
        data["pending"] = json!(pending);
    }
    let teacher = teacher_asked.filter(|s| !s.is_empty());
    if let Some(teacher) = teacher {
        data["teacher_asked"] = teacher.into();
    }
    let mut guide = GUIDE.to_owned();
    if quoted {
        guide.push_str(include_str!("../../resources/intent/quoted_roles.txt"));
    }
    let mut inputs = json!({"data":data,"model":model.model(),"guide":guide});
    if !samples.is_empty() {
        inputs["draft_check"] = json!([DRAFT, samples]);
    }
    if !settled.is_empty() {
        inputs["number_check"] = json!([UNDERSTOOD, clause, settled]);
    }
    let hash = digest(inputs);
    let keyed = stated_keys(&word_parts, &settled)?;
    if previous["input_sha256"] == hash {
        let mut answer = previous.clone();
        answer["reused"] = true.into();
        answer["ack_only"] = (truthy(&previous["ack_only"])
            && !direct_question(words)
            && !corrects_own_words(words))
        .into();
        if answer["writing"] == true
            && !truthy(&answer["draft_language_review"])
            && printed_exercises_only(&current, words)
        {
            answer["writing"] = false.into();
            answer["writing_withdrawn"] = true.into();
        }
        explain_stated(&mut answer, &keyed);
        return Ok(answer);
    }
    let mut props = Map::new();
    if !candidates.is_empty() {
        props.insert("number_status".into(),json!({"type":"array","items":properties(json!({"n":{"type":"integer","enum":candidates},"status":{"type":"string","enum":["explain","skip","not_question"]}}))}));
    }
    props.extend(fields(&FLAGS));
    if photos > 0 {
        props.extend(fields(&["material_study_only", "draft_requested"]));
    }
    let role_fields: Map<_, _> = data["parts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .map(|k| (k.clone(), properties(fields(&ROLES).into())))
        .collect();
    if !role_fields.is_empty() {
        props.insert("part_roles".into(), properties(json!(role_fields)));
    }
    if !pending.is_empty() {
        props.extend(fields(&["resend"]));
    }
    if teacher.is_some() {
        props.insert(
            "confirms".into(),
            json!({"type":"string","enum":["yes","no","unsure"]}),
        );
    }
    let schema = properties(props.into());
    let response = model.chat(
        &message(
            model.model(),
            &guide,
            &data,
            schema,
            4096,
            144 + 24 * candidates.len() + 40 * role_fields.len(),
        ),
        None,
        None,
    )?;
    let mut result = content(&response, "本地解析未完成")?;
    if !result.is_object() || FLAGS.iter().any(|k| !result[*k].is_boolean()) {
        return Err("本地解析结果无效".into());
    }
    if photos > 0
        && ["material_study_only", "draft_requested"]
            .iter()
            .any(|k| !result[*k].is_boolean())
    {
        return Err("本地解析缺少作文材料用途".into());
    }
    let mut roles = Map::new();
    if !role_fields.is_empty() {
        let returned = result["part_roles"]
            .as_object()
            .ok_or("本地解析缺少引用各条提问的用途")?;
        if returned.len() != role_fields.len() {
            return Err("本地解析缺少引用各条提问的用途".into());
        }
        for key in role_fields.keys() {
            let v = &result["part_roles"][key];
            if ROLES.iter().any(|k| !v[*k].is_boolean()) {
                return Err("本地解析缺少引用各条提问的用途".into());
            }
            roles.insert(
                key.clone(),
                json!(if v["writing"] == true {
                    "writing"
                } else if v["grammar"] == true && v["refers_to_example"] != true {
                    "general_rule"
                } else {
                    "other"
                }),
            );
        }
    }
    let mut explain = BTreeSet::new();
    let mut skip = BTreeSet::new();
    for m in items(&result["number_status"]) {
        if let Some(n) = m["n"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| candidates.contains(n))
        {
            match s(&m["status"]) {
                "explain" => {
                    explain.insert(n);
                }
                "skip" => {
                    skip.insert(n);
                }
                _ => {}
            }
        }
    }
    skip.retain(|n| !explain.contains(n));
    let check: BTreeSet<_> = settled.intersection(&explain).copied().collect();
    if !check.is_empty() {
        let target = check
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("、");
        let claim =
            format!("原话：{clause}。问题：说话人对提到的第 {target} 题是已经理解，还是请求讲解？");
        if scope(model, UNDERSTOOD, &claim, ["已懂", "要讲", "不确定"]).as_deref() == Some("已懂")
        {
            explain.retain(|n| !check.contains(n));
            skip.extend(check);
        }
    }
    let scoped: Vec<_> = settled.intersection(&skip).collect();
    let mut draft = false;
    if !samples.is_empty() && result["asks_meaning"] != true {
        let source = format!(
            "学生的问题：{}\n本次照片可见文字：\n{}",
            slice(words, 1500),
            samples.join("\n【下一张】\n")
        );
        if scope(model, DRAFT, &source, ["批改习作", "讲解试题", "不确定"]).as_deref()
            == Some("批改习作")
        {
            draft = true;
            result["writing"] = true.into();
            result["find_wrong"] = false.into();
            result["ack_only"] = false.into();
        }
    }
    let withdrawn = !draft && result["writing"] == true && printed_exercises_only(&current, words);
    if withdrawn {
        result["writing"] = false.into();
    }
    let mut out = json!({"explain":explain,"skip":skip,"find_wrong":result["find_wrong"],"writing":result["writing"],
        "knows_result":result["knows_result"],"resend":!pending.is_empty()&&result["resend"]==true,
        "ack_only":result["ack_only"]==true&&!direct_question(words)&&!corrects_own_words(words),"asks_meaning":result["asks_meaning"],
        "confirms":if teacher.is_some()&&matches!(s(&result["confirms"]),"yes"|"no"|"unsure"){&result["confirms"]}else{&Value::Null},
        "material_study_only":truthy(&result["material_study_only"])&&!truthy(&result["draft_requested"])&&explain.is_empty()&&result["find_wrong"]!=true,
        "part_roles":roles,"candidates":candidates,"model":model.model(),"input_sha256":hash,"reused":false});
    if draft {
        out["draft_language_review"] = true.into();
    }
    if withdrawn {
        out["writing_withdrawn"] = true.into();
    }
    if !scoped.is_empty() && PASSAGE.is_match(clause) {
        out["scoped_skip"] = json!({"numbers":scoped,"words":clause});
    }
    explain_stated(&mut out, &keyed);
    Ok(out)
}
