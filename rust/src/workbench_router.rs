//! Local workbench dispatcher. Window, mail, archive and service lifecycle are explicit host operations.
use crate::{
    balance::{self, Cache, HttpBalance},
    config::{Settings, truthy},
    cursor::ledger::put,
    history_api::{ApiError, HistoryApi},
    overview::{Runtime, overview, remote_state},
    settings_view::settings_view,
    store::Store,
    workbench_assets,
};
use chrono::{Local, SecondsFormat};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub mod http;
pub mod lan;
mod cache_photos;
mod question;
mod remote;
pub type Result<T> = std::result::Result<T, ApiError>;
pub struct Reply {
    pub status: u16,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}
impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            mime: "application/json; charset=utf-8",
            bytes: value.to_string().into_bytes(),
        }
    }
    pub fn error(e: ApiError) -> Self {
        let mut reply = Self::json(json!({"error":e.message}));
        reply.status = e.status;
        reply
    }
    fn empty() -> Self {
        Self {
            status: 204,
            mime: "application/json; charset=utf-8",
            bytes: vec![],
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub enum HostOperation {
    TestDeepseek,
    TestSearch,
    TestLocalModel,
    TestU2,
    RunArchive,
    TestMail,
    MailPreview,
    TestWecom,
    TestLayout,
    RemoteInput,
    RemoteFrame,
    Autostart,
    DesktopShortcut,
    OpenPath,
    RestartWorker,
    StopService,
}
pub trait Host {
    fn remote_now(&self, request_time: f64) -> f64 {
        request_time
    }
    fn wecom_window_present(&self) -> Option<bool> {
        None
    }
    fn original_text(&mut self, path: &Path) -> std::result::Result<String, String> {
        #[cfg(feature = "native-ocr")]
        { crate::answer_flow::evidence::original_text(path) }
        #[cfg(not(feature = "native-ocr"))]
        { let _ = path; Err("此版本未启用本地识图".into()) }
    }
    fn execute(
        &mut self,
        operation: HostOperation,
        settings: &Settings,
        db: &Connection,
        body: &Value,
    ) -> Result<Value>;
    fn frame(&mut self, settings: &Settings, width: Option<&str>) -> Result<Vec<u8>>;
    fn fetch_balance(&mut self, key: &str) -> std::result::Result<HttpBalance, String>;
}
pub struct Workbench {
    pub settings: Settings,
    store: Store,
    history: HistoryApi,
    bundle: PathBuf,
    balances: std::sync::Arc<std::sync::Mutex<Cache>>,
}
fn bad(msg: &str) -> ApiError {
    ApiError::bad(msg)
}
fn failure(msg: impl ToString) -> ApiError {
    ApiError {
        status: 500,
        message: msg.to_string(),
    }
}
fn string<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj[key].as_str().unwrap_or("")
}
fn required<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj.get(key)
        .ok_or_else(|| bad(&format!("'{key}'")))?
        .as_str()
        .ok_or_else(|| bad("请求内容不对"))
}
fn stamp(rt: &Runtime) -> String {
    rt.moment
        .with_timezone(&Local)
        .to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn time(rt: &Runtime) -> f64 {
    rt.moment.timestamp_micros() as f64 / 1e6
}
fn event(
    db: &Connection,
    rt: &Runtime,
    message: &str,
    qid: Option<i64>,
    group: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO events(at,level,text,question_id,group_name) VALUES(?,'INFO',?,?,?)",
        params![
            stamp(rt),
            message.chars().take(2000).collect::<String>(),
            qid,
            group
        ],
    )?;
    db.execute(
        "DELETE FROM events WHERE id<(SELECT MAX(id)-5000 FROM events)",
        [],
    )?;
    Ok(())
}
fn save_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp =
        NamedTempFile::new_in(path.parent().expect("file in data home")).map_err(failure)?;
    temp.write_all(bytes).map_err(failure)?;
    temp.persist(path).map_err(|e| failure(e.error))?;
    Ok(())
}
fn unlink(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(failure(e)),
    }
}
pub fn local_headers_valid(
    port: u16,
    hosts: &[&str],
    origins: &[&str],
    fetch_site: Option<&str>,
    extension: bool,
) -> bool {
    let [authority] = hosts else { return false };
    let authority = authority.to_ascii_lowercase();
    let suffix = if port == 80 {
        String::new()
    } else {
        format!(":{port}")
    };
    if authority != format!("localhost{suffix}") && authority != format!("127.0.0.1{suffix}") {
        return false;
    }
    if extension {
        return origins == [balance::EXTENSION];
    }
    (origins.is_empty() || origins == [format!("http://{authority}").as_str()])
        && fetch_site != Some("cross-site")
}
pub fn not_found() -> ApiError {
    ApiError {
        status: 404,
        message: "not found".into(),
    }
}
impl Workbench {
    pub fn open(home: &Path, bundle: &Path) -> Result<Self> {
        let settings = Settings::load(home);
        let store = Store::open(&home.join("autopilot.db"))?;
        for v in settings.values["groups"].as_array().into_iter().flatten() {
            if let Some(name) = v.as_str() {
                store.ensure_group(name, truthy(&settings.values["initially_enabled"][name]))?;
            }
        }
        let history = HistoryApi::open(
            home,
            settings.values["max_message_chars"]
                .as_u64()
                .unwrap_or(1500) as usize,
            settings.values["answer_delay_seconds"]
                .as_f64()
                .unwrap_or(300.),
        )?;
        Ok(Self {
            settings,
            store,
            history,
            bundle: bundle.to_owned(),
            balances: Default::default(),
        })
    }
    pub(crate) fn use_shared_balances(
        &mut self,
        balances: std::sync::Arc<std::sync::Mutex<Cache>>,
    ) {
        self.balances = balances;
    }
    pub(crate) fn reload(&mut self) -> Result<()> {
        let home = self.settings.home.clone();
        self.settings = Settings::load(&home);
        for v in self.settings.values["groups"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(name) = v.as_str() {
                self.store.ensure_group(
                    name,
                    truthy(&self.settings.values["initially_enabled"][name]),
                )?;
            }
        }
        self.history = HistoryApi::open(
            &home,
            self.settings.values["max_message_chars"]
                .as_u64()
                .unwrap_or(1500) as usize,
            self.settings.values["answer_delay_seconds"]
                .as_f64()
                .unwrap_or(300.),
        )?;
        Ok(())
    }
    fn view(&self) -> Result<Value> {
        settings_view(&self.settings, self.store.connection(), &self.bundle).map_err(failure)
    }
    pub fn get(
        &mut self,
        target: &str,
        device: &Value,
        rt: &Runtime,
        host: &mut dyn Host,
    ) -> Result<Reply> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        match path {
            cache_photos::LIST | cache_photos::THUMB => {
                cache_photos::require_local(device)?;
                cache_photos::get(self, query, path == cache_photos::THUMB)
            }
            "/api/overview" => {
                let mut body = overview(self.store.connection(), &self.settings, rt)?;
                if device["id"] == "local" && query == "check_intake=1" {
                    body["intake_probe"] = json!({
                        "window_present": host.wecom_window_present(),
                        "poll_seconds": self.settings.values["poll_seconds"],
                    });
                }
                Ok(Reply::json(body))
            }
            "/api/remote/state" => Ok(Reply::json(remote_state(
                self.store.connection(),
                string(device, "id"),
                time(rt),
            )?)),
            "/api/settings" => Ok(Reply::json(self.view()?)),
            "/api/balances" => Ok(Reply::json(self.balances.lock().unwrap().snapshot(
                self.store.connection(),
                &self.settings,
                rt.moment,
                false,
                &mut |k| host.fetch_balance(k),
            )?)),
            "/api/image" => {
                let (mime, bytes) = self.history.image(target)?;
                Ok(Reply {
                    status: 200,
                    mime,
                    bytes,
                })
            }
            "/api/remote/frame" => {
                let width = form_urlencoded::parse(query.as_bytes())
                    .filter_map(|(k, v)| (k == "w" && !v.is_empty()).then_some(v.into_owned()))
                    .last();
                Ok(Reply {
                    status: 200,
                    mime: "image/jpeg",
                    bytes: host.frame(&self.settings, width.as_deref())?,
                })
            }
            _ => {
                if let Some(response) = self.history.get(target) {
                    Ok(Reply::json(response?))
                } else {
                    let (mime, bytes) = workbench_assets::get(&self.bundle.join("ui"), target)
                        .map_err(failure)?
                        .ok_or_else(not_found)?;
                    Ok(Reply {
                        status: 200,
                        mime,
                        bytes,
                    })
                }
            }
        }
    }
    pub fn post(
        &mut self,
        target: &str,
        body: &Value,
        device: &Value,
        rt: &Runtime,
        host: &mut dyn Host,
    ) -> Result<Reply> {
        let path = target.split('?').next().unwrap_or("");
        if !body.is_object() {
            return Err(bad("请求内容不对"));
        }
        if matches!(target, balance::U2_SYNC | balance::YOUDAO_SYNC) {
            let tx = self
                .store
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            balance::receive(&tx, &self.settings, path, body, rt.moment)?;
            tx.commit()?;
            return Ok(Reply::empty());
        }
        let local = string(device, "id") == "local";
        let result = match path {
            "/api/settings" => {
                let changes = body
                    .get("changes")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if !local && changes.keys().any(|k| k.starts_with("remote_")) {
                    return Err(bad("这个操作只能在电脑上做"));
                }
                self.settings.save(&changes).map_err(ApiError::bad)?;
                self.reload()?;
                event(
                    self.store.connection(),
                    rt,
                    &format!(
                        "设置已更新：{}",
                        changes.keys().cloned().collect::<Vec<_>>().join("、")
                    ),
                    None,
                    None,
                )?;
                self.view()?
            }
            "/api/key" | "/api/u2-key" | "/api/youdao-key" | "/api/mail-key" => {
                self.credential(path, body, rt)?;
                self.view()?
            }
            "/api/balances/refresh" => self.balances.lock().unwrap().snapshot(
                self.store.connection(),
                &self.settings,
                rt.moment,
                true,
                &mut |k| host.fetch_balance(k),
            )?,
            "/api/pause" => {
                let paused = truthy(&body["paused"]);
                self.store.put("paused", &json!(paused))?;
                event(
                    self.store.connection(),
                    rt,
                    if paused {
                        "已暂停全部"
                    } else {
                        "已恢复运行"
                    },
                    None,
                    None,
                )?;
                overview(self.store.connection(), &self.settings, rt)?
            }
            "/api/group/toggle"
            | "/api/group/add"
            | "/api/group/remove"
            | "/api/group/reset"
            | "/api/group/calibrate" => {
                self.group(path, body, rt)?;
                overview(self.store.connection(), &self.settings, rt)?
            }
            "/api/question/action" => {
                if body["action"] == "add_photos" {
                    cache_photos::require_local(device)?;
                    return cache_photos::add(self, body, rt, host).map(Reply::json);
                }
                return question::action(self, body, rt).map(Reply::json);
            }
            "/api/remote/take"
            | "/api/remote/release"
            | "/api/remote/heartbeat"
            | "/api/remote/input"
            | "/api/remote/pair-code"
            | "/api/remote/forget" => {
                return remote::action(self, path, body, device, rt, host).map(Reply::json);
            }
            "/api/system/autostart" => {
                host.execute(
                    HostOperation::Autostart,
                    &self.settings,
                    self.store.connection(),
                    body,
                )?;
                self.view()?
            }
            _ => {
                let op = match path {
                    "/api/test/deepseek" => HostOperation::TestDeepseek,
                    "/api/test/zyb" => HostOperation::TestSearch,
                    "/api/test/local-model" => HostOperation::TestLocalModel,
                    "/api/test/u2" => HostOperation::TestU2,
                    "/api/test/wecom" => HostOperation::TestWecom,
                    "/api/test/layout" => HostOperation::TestLayout,
                    "/api/test/mail" => HostOperation::TestMail,
                    "/api/mail/preview" => HostOperation::MailPreview,
                    "/api/archive/run" => {
                        if string(&self.settings.public(), "archive_repo_dir")
                            .trim()
                            .is_empty()
                        {
                            return Err(bad("请先填写归档仓库目录并保存设置"));
                        }
                        HostOperation::RunArchive
                    }
                    "/api/system/shortcut" => HostOperation::DesktopShortcut,
                    "/api/system/open" => HostOperation::OpenPath,
                    "/api/service/restart-worker" => HostOperation::RestartWorker,
                    "/api/service/stop" => HostOperation::StopService,
                    _ => return Err(not_found()),
                };
                host.execute(op, &self.settings, self.store.connection(), body)?
            }
        };
        Ok(Reply::json(result))
    }
    fn credential(&mut self, path: &str, body: &Value, rt: &Runtime) -> Result<()> {
        let home = &self.settings.home;
        let db = self.store.connection();
        let k = string(body, "key").trim();
        let message = match path {
            "/api/key" => {
                let file = home.join("deepseek.key");
                let exists = file.exists();
                if k.is_empty() {
                    unlink(&file)?
                } else {
                    save_file(&file, k.as_bytes())?
                }
                db.execute("UPDATE questions SET next_try_at=0 WHERE last_error LIKE '%KEY_MISSING%' OR last_error LIKE '%HTTP_401%'",[])?;
                if !k.is_empty() {
                    "DeepSeek Key 已保存"
                } else if exists {
                    "DeepSeek Key 已清除"
                } else {
                    return Ok(());
                }
            }
            "/api/u2-key" => {
                let p = home.join("u2.key");
                if k.is_empty() {
                    unlink(&p)?;
                    "U2-Flash Key 已清除"
                } else {
                    save_file(&p, k.as_bytes())?;
                    "U2-Flash Key 已保存"
                }
            }
            "/api/mail-key" => {
                let p = home.join("mail.key");
                let text: String = k.chars().filter(|c| !c.is_whitespace()).collect();
                db.execute("DELETE FROM kv WHERE key='mail_notice:error'", [])?;
                if text.is_empty() {
                    unlink(&p)?;
                    "发信邮箱的授权码已清除"
                } else {
                    save_file(&p, text.as_bytes())?;
                    "发信邮箱的授权码已保存"
                }
            }
            _ => {
                let p = home.join("youdao.key");
                if body["clear"] == true {
                    unlink(&p)?;
                    "有道应用凭证已清除"
                } else {
                    let k = string(body, "app_key").trim();
                    let secret = string(body, "app_secret").trim();
                    if k.is_empty() || secret.is_empty() {
                        return Err(bad("请同时填写应用 ID 和应用密钥"));
                    }
                    save_file(
                        &p,
                        json!({"app_key":k,"app_secret":secret})
                            .to_string()
                            .as_bytes(),
                    )?;
                    "有道应用凭证已保存"
                }
            }
        };
        event(db, rt, message, None, None)
    }
    fn group(&mut self, path: &str, body: &Value, rt: &Runtime) -> Result<()> {
        let name = if path == "/api/group/add" {
            string(body, "name").trim()
        } else {
            required(body, "name")?
        };
        let mut groups = self.settings.values["groups"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let message = match path {
            "/api/group/toggle" => {
                let yes = body
                    .get("enabled")
                    .ok_or_else(|| bad("'enabled'"))
                    .map(truthy)?;
                self.store.set_enabled(name, yes)?;
                format!("{name} 已{}", if yes { "开启" } else { "关闭" })
            }
            "/api/group/add" => {
                if name.is_empty() {
                    return Err(bad("群名称不能为空"));
                }
                if !groups.contains(&json!(name)) {
                    groups.push(json!(name));
                    self.settings
                        .save(&[("groups".into(), json!(groups))].into_iter().collect())
                        .map_err(ApiError::bad)?;
                    self.reload()?;
                }
                format!("已添加群 {name}")
            }
            "/api/group/remove" => {
                groups.retain(|g| g != name);
                self.settings
                    .save(&[("groups".into(), json!(groups))].into_iter().collect())
                    .map_err(ApiError::bad)?;
                self.reload()?;
                self.store
                    .connection()
                    .execute("UPDATE groups SET enabled=0 WHERE name=?", [name])?;
                format!("已移除群 {name}")
            }
            _ => {
                if !groups.contains(&json!(name)) {
                    return Err(bad("没有这个群"));
                }
                let skip = truthy(&body["skip_open"]);
                self.store.put(
                    &format!("calibrate:{name}"),
                    &json!({"at":time(rt),"skip_open":skip}),
                )?;
                let note = format!(
                    "{name}：已请求校准已读位置，下一次读取时把当前最新画面都算已读{}",
                    if skip {
                        "，并跳过这个群未发完的题"
                    } else {
                        ""
                    }
                );
                return event(self.store.connection(), rt, &note, None, Some(name));
            }
        };
        event(self.store.connection(), rt, &message, None, None)
    }
}
