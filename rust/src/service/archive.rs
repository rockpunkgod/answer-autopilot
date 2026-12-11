//! Off-duty question archive, git and the local-workbench archive job.
mod material;
mod render;
#[cfg(test)]
mod tests;
use crate::{
    completion,
    config::{Settings, truthy},
    cursor::ledger::kv,
    history_api::ApiError,
    settings_view::key,
    store::rows,
    usage::Usage,
};
use chrono::{Local, SecondsFormat, Utc};
pub use material::collect;
use regex::Regex;
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
static SPEC: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../resources/archive.json")).unwrap());
static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\\/:*?"<>|]+"#).unwrap());
static DAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap());
pub type Model<'a> = dyn FnMut(&str, i64, &str, &str) -> Result<Value, String> + 'a;
fn err(e: impl ToString) -> String {
    e.to_string()
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn or<'a>(s: &'a str, default: &'a str) -> &'a str {
    if s.is_empty() { default } else { s }
}
fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn strings<'a>(v: &'a Value, k: &str) -> Vec<&'a str> {
    list(v, k).iter().filter_map(Value::as_str).collect()
}
fn limit(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
fn display(v: &Value) -> String {
    if v.is_null() {
        "None".into()
    } else if let Some(s) = v.as_str() {
        s.into()
    } else {
        v.to_string()
    }
}
fn id(v: &Value) -> i64 {
    v["id"].as_i64().unwrap_or(0)
}
fn safe(s: &str) -> String {
    or(FORBIDDEN.replace_all(s, "_").trim(), "未命名").to_owned()
}
fn now() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn put(db: &Connection, k: &str, v: &Value) -> Result<(), String> {
    db.execute(
        "INSERT INTO kv(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![k, v.to_string()],
    )
    .map_err(err)?;
    Ok(())
}
fn atomic(path: &Path, b: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("归档路径无效")?;
    fs::create_dir_all(parent).map_err(err)?;
    let mut f = NamedTempFile::new_in(parent).map_err(err)?;
    f.write_all(b).map_err(err)?;
    f.persist(path).map_err(err)?;
    Ok(())
}
fn write(path: &Path, text: &str) -> Result<(), String> {
    #[cfg(windows)]
    let content = text.replace('\n', "\r\n");
    #[cfg(not(windows))]
    let content = text;
    atomic(path, content.as_bytes())
}
fn write_json(path: &Path, data: &Value) -> Result<(), String> {
    let mut b = vec![];
    let format = serde_json::ser::PrettyFormatter::with_indent(b" ");
    data.serialize(&mut serde_json::Serializer::with_formatter(&mut b, format))
        .map_err(err)?;
    write(path, std::str::from_utf8(&b).map_err(err)?)
}
fn read(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({}))
}
fn page(repo: &Path, name: &str) -> Result<PathBuf, String> {
    let path = Path::new(name);
    if name.is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("归档索引的页面路径无效".into());
    }
    Ok(repo.join(path))
}
fn git(repo: &Path, args: &[&str], check: bool) -> Result<String, String> {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    match super::host::timed_output(&mut c, Duration::from_secs(120), "git 超时") {
        Ok(v) => Ok(v),
        Err(_) if !check => Ok(String::new()),
        Err(e) => Err(format!("git {} 失败：{}", args[0], limit(&e.message, 300))),
    }
}
fn ensure(repo: &Path, remote: &str) -> Result<(), String> {
    fs::create_dir_all(repo).map_err(err)?;
    if !repo.join(".git").exists() {
        git(repo, &["init", "-b", "main"], true)?;
    }
    if !remote.is_empty() {
        let current = git(repo, &["remote", "get-url", "origin"], false)?;
        if current != remote {
            git(
                repo,
                &[
                    "remote",
                    if current.is_empty() { "add" } else { "set-url" },
                    "origin",
                    remote,
                ],
                true,
            )?;
        }
    }
    Ok(())
}
fn csv_table(repo: &Path, added: &[Vec<String>]) -> Result<Vec<Vec<String>>, String> {
    let path = repo.join("pain-points.csv");
    let mut bytes = fs::read(&path).unwrap_or_default();
    let new = !path.exists();
    if new {
        bytes.extend_from_slice(&[0xef, 0xbb, 0xbf])
    }
    {
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(&mut bytes);
        if new {
            writer
                .write_record(strings(&SPEC, "CSV_HEADER"))
                .map_err(err)?
        }
        for row in added {
            writer.write_record(row).map_err(err)?
        }
        writer.flush().map_err(err)?;
    }
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(bytes.as_slice());
    let headers = reader.headers().map_err(err)?.clone();
    let positions: Vec<_> = strings(&SPEC, "CSV_HEADER")
        .iter()
        .map(|key| headers.iter().position(|h| h == *key))
        .collect();
    let records = reader
        .records()
        .map(|r| {
            r.map(|record| {
                positions
                    .iter()
                    .map(|p| p.and_then(|p| record.get(p)).unwrap_or("").to_owned())
                    .collect()
            })
        })
        .collect::<Result<_, _>>()
        .map_err(err)?;
    atomic(&path, &bytes)?;
    Ok(records)
}
fn summarize(repo: &Path, items: &[Value], model: &mut Model<'_>) -> Result<(), String> {
    let mut occ = vec![];
    let mut links = BTreeMap::new();
    for it in items {
        let relative = s(it, "file");
        let sc = read(&page(repo, relative)?.with_extension("json"));
        for o in list(&sc, "occurrences") {
            let n = id(o);
            occ.push((
                n,
                s(&sc["entry"], "kind").to_owned(),
                or(s(&o["pain"], "pain_point"), "学生未说明具体卡点").to_owned(),
            ));
            links.insert(n, relative.to_owned());
        }
    }
    occ.sort();
    let occ = &occ[occ.len().saturating_sub(400)..];
    if occ.is_empty() {
        return Ok(());
    }
    let lines = occ
        .iter()
        .map(|(i, k, p)| format!("#{i}（{k}）：{p}"))
        .collect::<Vec<_>>();
    let ids = occ.iter().map(|i| i.0).collect::<Vec<_>>();
    if let Some(groups) = material::groups(
        model,
        "archive_pain_summary",
        0,
        "SUMMARY_PROMPT",
        &lines,
        &ids,
    ) {
        write(
            &repo.join("痛点汇总.md"),
            &render::summary(&groups, &links, occ.len()),
        )?;
    }
    Ok(())
}
fn process(
    cfg: &Settings,
    db: &Connection,
    repo: &Path,
    manual: bool,
    model: &mut Model<'_>,
    retry_wait: impl FnOnce(),
) -> Result<Value, String> {
    let remote = cfg.values["archive_remote"].as_str().unwrap_or("").trim();
    ensure(repo, remote)?;
    let after = kv(db, "archive:last_id")
        .map_err(err)?
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0);
    let index_file = repo.join("index.json");
    let mut index = read(&index_file);
    let mut items = list(&index, "items").to_vec();
    let mut archived = BTreeSet::new();
    for it in &items {
        if let Some(i) = it["first_id"].as_i64() {
            archived.insert(i);
        }
        let f = s(it, "file");
        if !f.is_empty() {
            let v = read(&page(repo, f)?.with_extension("json"));
            archived.extend(
                list(&v, "occurrences")
                    .iter()
                    .filter_map(|o| o["id"].as_i64()),
            );
        }
    }
    let entries = collect(db, after, index_file.exists().then_some(&archived), 500)?;
    put(
        db,
        "activity:archive",
        &json!({"what":format!("整理归档：{} 道新题",entries.len()),"group":null,"question_id":null,"since":Utc::now().timestamp_micros()as f64/1e6}),
    )?;
    let mut additions = vec![];
    for e in &entries {
        let n = id(e);
        let pain = material::pain(e, model);
        let who = if truthy(&cfg.values["archive_anonymize"]) {
            format!(
                "S{}",
                &format!(
                    "{:x}",
                    Sha1::digest(format!("{}|{}", s(e, "group"), s(e, "student")).as_bytes())
                )[..6]
            )
        } else {
            s(e, "student").to_owned()
        };
        let date = limit(or(s(e, "created_at"), &now()), 10);
        if !DAY.is_match(&date) {
            return Err("工单日期无法写入归档".into());
        }
        let key = material::problem_key(e);
        let occurrence = json!({"id":n,"date":date,"group":e["group"],"who":who,"targets":e["targets"],"asked":e["asked"],"summary":e["summary"],"pain":pain});
        let (position, relative, mut side, first) =
            if let Some(index) = material::duplicate(&items, &key) {
                let file = s(&items[index], "file").to_owned();
                let path = page(repo, &file)?.with_extension("json");
                if !path.is_file() {
                    return Err(format!("归档索引缺少侧车文件：{file}"));
                }
                let mut side = read(&path);
                let mut oc = list(&side, "occurrences").to_vec();
                if !oc.iter().any(|o| id(o) == n) {
                    oc.push(occurrence)
                }
                side["occurrences"] = json!(oc);
                let first = if side["entry"].is_object() {
                    side["entry"].clone()
                } else {
                    e.clone()
                };
                (index, file, side, first)
            } else {
                let file = format!(
                    "{date}/{}/q{n}-{}.md",
                    safe(s(e, "group")),
                    safe(s(e, "kind"))
                );
                let mut first = e.clone();
            first.as_object_mut().unwrap().shift_remove("images");
                let side = json!({"entry":first,"occurrences":[occurrence]});
                items.push(json!({"key":key,"file":file,"first_id":n}));
                (items.len() - 1, file, side, first)
            };
        if truthy(&cfg.values["archive_anonymize"]) {
            // The local order ID preserves the link to the original student.
            // Only this newly written/re-rendered page is changed.
            let first_alias = side["occurrences"][0]["who"].clone();
            side["entry"]["student"] = first_alias;
        }
        let file = page(repo, &relative)?;
        let folder = file.parent().unwrap();
        fs::create_dir_all(folder).map_err(err)?;
        let mut links = vec![];
        if truthy(&cfg.values["archive_include_images"]) {
            for (i, p) in strings(e, "images").iter().map(Path::new).enumerate() {
                if p.is_file() {
                    let name = format!(
                        "q{n}-{}.{}",
                        i + 1,
                        p.extension().and_then(|s| s.to_str()).unwrap_or("jpg")
                    );
                    fs::copy(p, folder.join(&name)).map_err(err)?;
                    links.push(name);
                }
            }
        }
        side["merged"] = json!(material::merged(list(&side, "occurrences"), model, n));
        let oc = list(&side, "occurrences");
        let count = oc.len();
        items[position]["count"] = json!(count);
        let page_text = render::question(&first, &oc[0]["pain"], &who, &links, &side);
        write_json(&file.with_extension("json"), &side)?;
        write(&file, &page_text)?;
        additions.push(vec![
            date,
            n.to_string(),
            s(e, "group").into(),
            who,
            s(e, "kind").into(),
            s(e, "targets").into(),
            s(&pain, "pain_point").into(),
            strings(&pain, "knowledge_points").join("、"),
            strings(&pain, "error_types").join("、"),
            s(&pain, "advice").into(),
            relative,
            count.to_string(),
        ]);
    }
    index["items"] = json!(items);
    write_json(&index_file, &index)?;
    if !entries.is_empty() {
        summarize(repo, &items, model)?;
        let records = csv_table(repo, &additions)?;
        for date in additions.iter().map(|v| &v[0]).collect::<BTreeSet<_>>() {
            write(
                &repo.join(date).join("README.md"),
                &render::day(date, &records),
            )?;
        }
        let mut days = fs::read_dir(repo)
            .map_err(err)?
            .flatten()
            .filter(|p| p.path().is_dir())
            .map(|p| p.file_name().to_string_lossy().into_owned())
            .filter(|v| DAY.is_match(v))
            .collect::<Vec<_>>();
        days.sort_by(|a, b| b.cmp(a));
        write(
            &repo.join("README.md"),
            &format!(
                "# 答疑题目档案\n\n- [痛点汇总（按次数）](痛点汇总.md)\n\n{}\n",
                days.iter()
                    .map(|d| format!("- [{d}]({d}/README.md)"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        )?;
    }
    let mut result = json!({"count":entries.len(),"committed":false,"pushed":false,"at":now()});
    if !entries.is_empty() {
        git(repo, &["add", "-A"], true)?;
        if !git(repo, &["status", "--porcelain"], true)?.is_empty() {
            git(
                repo,
                &[
                    "commit",
                    "-m",
                    &format!(
                        "答疑归档：{} 道题（#{}–#{}）",
                        entries.len(),
                        id(&entries[0]),
                        id(entries.last().unwrap())
                    ),
                ],
                true,
            )?;
            result["committed"] = json!(true);
        }
        put(
            db,
            "archive:last_id",
            &json!(after.max(entries.iter().map(id).max().unwrap_or(after))),
        )?;
    }
    // rev-list returns no count when there is no upstream, so a push is needed.
    if truthy(&cfg.values["archive_push"])
        && !remote.is_empty()
        && (result["committed"] == true
            || manual
            || git(repo, &["rev-list", "--count", "@{u}..HEAD"], false)? != "0")
    {
        let push = || git(repo, &["push", "-u", "origin", "HEAD"], true);
        match push().or_else(|_| {
            retry_wait();
            push()
        }) {
            Ok(_) => result["pushed"] = json!(true),
            Err(e) => result["error"] = json!(e),
        }
    }
    put(db, "archive:last_run", &result)?;
    Ok(result)
}
pub fn run_with_model(
    cfg: &Settings,
    db: &Connection,
    manual: bool,
    model: &mut Model<'_>,
) -> Result<Value, String> {
    let directory = cfg.values["archive_repo_dir"].as_str().unwrap_or("").trim();
    if directory.is_empty() {
        return Err("请先在设置页填写归档仓库目录".into());
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(cfg.home.join("archive.lock"))
        .map_err(err)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(20))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err("Resource busy; bounded wait expired".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let result = process(cfg, db, Path::new(directory), manual, model, || {
        thread::sleep(Duration::from_secs(15));
    });
    if let Err(e) = &result {
        put(
            db,
            "archive:last_run",
            &json!({"error":limit(e,300),"at":now()}),
        )?
    }
    db.execute("DELETE FROM kv WHERE key='activity:archive'", [])
        .map_err(err)?;
    result
}
pub fn run(cfg: &Settings, db: &Connection, manual: bool) -> Result<Value, String> {
    run_with_model(cfg, db, manual, &mut |purpose, n, prompt, user| {
        let usage = Usage::new(&cfg.home);
        let usage = if n > 0 { usage.for_question(n) } else { usage };
        let opts = completion::Options {
            base: cfg.values["deepseek_base_url"].as_str().unwrap_or(""),
            model: cfg.values["classify_model"].as_str().unwrap_or(""),
            json_mode: true,
            max_tokens: None,
            proxy_port: cfg.values["model_proxy_port"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok()),
            timeout: Duration::from_secs(if purpose == "pain_points" { 120 } else { 180 }),
            attempts: 2,
            purpose,
        };
        let resp = completion::chat(
            &opts,
            &[
                json!({"role":"system","content":prompt}),
                json!({"role":"user","content":user}),
            ],
            &key(&cfg.home, "deepseek.key", "DEEPSEEK_API_KEY"),
            &usage,
            |_, _, _| {},
        )?;
        serde_json::from_str(&resp).map_err(err)
    })
}
pub fn start_manual(cfg: &Settings) -> Result<Value, ApiError> {
    if cfg.values["archive_repo_dir"]
        .as_str()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        return Err(ApiError::bad("请先填写归档仓库目录并保存设置"));
    }
    let home = cfg.home.clone();
    let db = Connection::open(home.join("autopilot.db"))?;
    db.busy_timeout(Duration::from_secs(30))?;
    thread::Builder::new()
        .name("archive".into())
        .spawn(move || {
            let cfg = Settings::load(&home);
            let (level, message) = match run(&cfg, &db, true) {
                Err(e) => ("WARN", format!("手动整理失败：{e}")),
                Ok(v) => (
                    "INFO",
                    format!(
                        "手动整理：归档 {} 道题{}{}",
                        v["count"],
                        if v["pushed"] == true {
                            "，已推送"
                        } else if v["committed"] == true {
                            "，已提交到本地仓库"
                        } else {
                            ""
                        },
                        if let Some(e) = v["error"].as_str() {
                            format!("；推送失败：{e}")
                        } else {
                            String::new()
                        }
                    ),
                ),
            };
            let _ = super::supervisor::event(&db, level, &message);
        })
        .map_err(|e| ApiError {
            status: 500,
            message: e.to_string(),
        })?;
    Ok(json!({"started":true}))
}
