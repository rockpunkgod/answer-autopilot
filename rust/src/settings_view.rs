//! Desktop settings fields assembled from the local data directory and host.
use crate::config::Settings;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::BTreeSet,
    env, fs,
    io::Read,
    net::{Ipv4Addr, ToSocketAddrs, UdpSocket},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};

static MAIL: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("mail_settings.json")).unwrap());
static VIRTUAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)tun|tap|vEthernet|WSL|Docker|VMware|VirtualBox|Hyper-V|Loopback|sing|clash|tailscale|zerotier|radmin|hamachi|蓝牙|Bluetooth").unwrap()
});
type Adapters = Vec<(String, String)>;
static NETWORK: Mutex<Option<(Instant, Adapters)>> = Mutex::new(None);

fn usable(addr: Ipv4Addr) -> bool {
    let [a, b, c, d] = addr.octets();
    addr.is_private()
        || a == 0
        || a >= 240
        || (a == 192 && b == 0 && c == 0 && d != 9 && d != 10)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
}
fn fallback_addresses() -> Adapters {
    let mut ips = BTreeSet::new();
    if let Some(host) = env::var_os("COMPUTERNAME").or_else(|| env::var_os("HOSTNAME"))
        && let Ok(addresses) = (host.to_string_lossy().as_ref(), 0).to_socket_addrs()
    {
        ips.extend(addresses.filter_map(|a| match a.ip() {
            std::net::IpAddr::V4(v) if usable(v) => Some(v),
            _ => None,
        }));
    }
    if let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0))
        && socket.connect(("192.0.2.1", 9)).is_ok()
        && let Ok(std::net::SocketAddr::V4(address)) = socket.local_addr()
        && usable(*address.ip())
    {
        ips.insert(*address.ip());
    }
    ips.into_iter()
        .map(|ip| (ip.to_string(), String::new()))
        .collect()
}
fn adapter_query() -> Option<String> {
    let script = r#"[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.PrefixOrigin -in 'Dhcp','Manual' -and $_.AddressState -eq 'Preferred' } | ForEach-Object { "$($_.IPAddress)$([char]9)$($_.InterfaceAlias)" }"#;
    let mut command = Command::new("powershell");
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain while the process runs so even a host with many adapters can finish.
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).ok()?;
        String::from_utf8(bytes).ok()
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(20) => {
                thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    reader.join().ok().flatten()
}
pub(crate) fn adapters() -> Adapters {
    let mut cache = NETWORK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, items)) = &*cache
        && at.elapsed() < Duration::from_secs(60)
    {
        return items.clone();
    }
    let mut items = Vec::new();
    if let Some(output) = adapter_query() {
        for line in output.lines() {
            let (ip, name) = line.trim().split_once('\t').unwrap_or((line.trim(), ""));
            if ip.parse::<Ipv4Addr>().is_ok_and(usable) && !VIRTUAL.is_match(name) {
                items.push((ip.to_owned(), name.to_owned()))
            }
        }
    }
    if items.is_empty() {
        items = fallback_addresses()
    }
    items.sort_by_key(|(address, name)| {
        let alias = name.to_ascii_lowercase();
        (
            !(alias.contains("wlan")
                || alias.contains("wifi")
                || alias.contains("wi-fi")
                || alias.contains("无线")),
            !address.starts_with("192.168."),
            address.clone(),
        )
    });
    *cache = Some((Instant::now(), items.clone()));
    items
}

pub(crate) fn key(home: &Path, file: &str, variable: &str) -> String {
    let value = fs::read_to_string(home.join(file)).unwrap_or_default();
    if value.trim().is_empty() {
        env::var(variable).unwrap_or_default().trim().to_owned()
    } else {
        value.trim().to_owned()
    }
}
fn hint(key: &str, min: usize) -> String {
    let chars: Vec<_> = key.chars().collect();
    if chars.len() <= min {
        String::new()
    } else {
        format!(
            "…{}",
            chars[chars.len().saturating_sub(4)..]
                .iter()
                .collect::<String>()
        )
    }
}
pub(crate) fn youdao_keys(home: &Path) -> (String,String) {
    let filename = home.join("youdao.key");
    let credentials = if filename.is_file() {
        match fs::read(&filename)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            Some(v) => v,
            None => return (String::new(),String::new()),
        }
    } else {
        Value::Null
    };
    let pick = |field: &str, var: &str| {
        credentials[field]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| env::var(var).unwrap_or_default())
    };
    (pick("app_key", "YOUDAO_ERASE_APP_KEY"),pick("app_secret", "YOUDAO_ERASE_APP_SECRET"))
}
pub(crate) fn youdao(home: &Path) -> Value {
    let (app_key,app_secret)=youdao_keys(home);
    json!({"youdao_configured":!app_key.is_empty()&&!app_secret.is_empty(),"youdao_key_hint":hint(&app_key,0)})
}

fn kv(db: &Connection, k: &str) -> Result<Option<Value>, String> {
    let s: Option<String> = db
        .query_row("SELECT value FROM kv WHERE key=?", [k], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    s.map(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        .transpose()
}
pub fn settings_view(settings: &Settings, db: &Connection, bundle: &Path) -> Result<Value, String> {
    let mut value = settings.public();
    value["duty_hours_hint"] = json!("全天收题，仅在作答时段内开始处理新题并调用 DeepSeek。时段外收到的题，到点后先回“收到”再讲解。留空表示全天作答，跨午夜可填 20:00-08:00。");
    value["chat_size_hint"] = json!("按聊天区物理像素判断，宽或高低于下限都会提醒将企业微信窗口最大化，同一状态每小时最多提醒一次。");
    let home = &settings.home;
    let deepseek = key(home, "deepseek.key", "DEEPSEEK_API_KEY");
    let u2 = key(home, "u2.key", "UNISOUND_API_KEY");
    value["youdao_credentials"] = youdao(home);
    value["u2_configured"] = json!(!u2.is_empty());
    value["u2_key_hint"] = json!(hint(&u2, 8));
    value["archive_last_run"] = kv(db, "archive:last_run")?.unwrap_or_default();
    value["archive_last_id"] = kv(db, "archive:last_id")?.unwrap_or(json!(0));
    value["mail_configured"] =
        json!(fs::read_to_string(home.join("mail.key")).is_ok_and(|s| !s.trim().is_empty()));
    value["mail_error"] = kv(db, "mail_notice:error")?.unwrap_or_default();
    let domain = value["mail_address"]
        .as_str()
        .unwrap_or("")
        .trim()
        .rsplit('@')
        .next()
        .unwrap_or("")
        .to_lowercase();
    let preset = &MAIL["presets"][&domain];
    let known = preset.get(0).and_then(Value::as_str).unwrap_or("");
    let user_smtp = value["mail_smtp_host"].as_str().unwrap_or("").trim();
    let host = if user_smtp.is_empty() {
        known
    } else {
        user_smtp
    };
    let port = value["mail_smtp_port"]
        .as_i64()
        .filter(|&p| p != 0)
        .unwrap_or_else(|| {
            if host == known {
                preset.get(1).and_then(Value::as_i64).unwrap_or(465)
            } else {
                465
            }
        });
    value["mail_server"] = json!(if host.is_empty() {
        String::new()
    } else {
        format!("{host}:{port}")
    });
    value["mail_categories"] = MAIL["categories"].clone();
    let devices = kv(db, "remote:devices")?.unwrap_or_default();
    let mut visible:Vec<_>=devices.as_object().into_iter().flat_map(|o|o.values()).map(|d|{
        json!({"id":d["id"],"name":d["name"],"paired_at":d["paired_at"],"last_seen":d["last_seen"]})
    }).collect();
    visible.sort_by(|a, b| {
        a["paired_at"]
            .as_f64()
            .unwrap_or_default()
            .total_cmp(&b["paired_at"].as_f64().unwrap_or_default())
    });
    value["remote_devices"] = json!(visible);
    value["remote_addresses"] = json!(adapters());
    let default = fs::read_to_string(bundle.join("answer_spec.md"))
        .map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
        .unwrap_or_else(|_| if !bundle.is_dir() {
            include_str!("../../helpdesk/autopilot/answer_spec.md").replace("\r\n","\n").replace('\r',"\n")
        } else {
            "最后必须单独一段，以【汇总】开头，按原题号给出答案；没有题号答案时写【汇总】无。"
                .into()
        });
    let custom = settings.values["answer_spec"].as_str().unwrap_or("").trim();
    value["answer_spec_effective"] = json!(if custom.is_empty() { &default } else { custom });
    value["answer_spec_default"] = json!(default);
    value["answer_spec_custom"] = json!(!custom.is_empty());
    value["key_configured"] = json!(!deepseek.is_empty());
    value["key_hint"] = json!(hint(&deepseek, 8));
    value["autostart"] = json!(
        PathBuf::from(env::var_os("APPDATA").unwrap_or_default())
            .join("Microsoft/Windows/Start Menu/Programs/Startup/Answer Autopilot.lnk")
            .is_file()
    );
    value["frozen"] = json!(true);
    value["log_path"] = json!(home.join("autopilot.log"));
    value["executable"] = json!(env::current_exe().map_err(|e| e.to_string())?);
    Ok(value)
}
