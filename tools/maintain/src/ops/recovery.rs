use super::*;
use anyhow::{bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Args)]
pub(super) struct Rollback {
    #[arg(long)]
    pub backup_dir: PathBuf,
    #[arg(long)]
    pub home: PathBuf,
    #[arg(long)]
    pub install_dir: PathBuf,
    #[arg(long, default_value_t = 8770)]
    pub port: u16,
    #[arg(long)]
    pub restore_db: Option<PathBuf>,
    #[arg(long)]
    pub disaster_restore_auth: Option<String>,
    #[arg(long)]
    pub acknowledge_irreversible_external_sends: bool,
    #[arg(long)]
    pub confirm_rollback: bool,
}
pub(super) fn schema_guard(now: &Value, target: &Value, restore: Option<&Path>) -> Result<bool> {
    let schema = |v: &Value| {
        v["schema_version"]
            .as_i64()
            .or_else(|| v["schema_version"].as_str()?.parse().ok())
            .unwrap_or(1)
    };
    let incompatible = schema(now) > schema(target) || truth(&now["irreversible_schema_migration"]);
    ensure!(
        !incompatible || restore.is_some(),
        "检测到不可逆数据库迁移，禁止仅替换旧二进制回滚。需提供 --restore-db 及独立灾难恢复授权"
    );
    Ok(incompatible)
}
struct Snapshot {
    qs: BTreeMap<i64, Value>,
    kv: BTreeMap<String, String>,
    msgs: [i64; 4],
    events: [i64; 2],
    digest: String,
}
fn snapshot(p: &Path) -> Result<Snapshot> {
    let db = database::ro(p)?;
    let mut st=db.prepare("SELECT id,coalesce(status,''),coalesce(ack_state,''),coalesce(ack_at,0),coalesce(sent_segments,0),coalesce(sent_at,''),coalesce(updated_at,0),coalesce(attempts,0) FROM questions ORDER BY id")?;
    let qs=st.query_map([],|r|Ok((r.get(0)?,json!({"status":r.get::<_,String>(1)?,"ack_state":r.get::<_,String>(2)?,"ack_at":r.get::<_,f64>(3)?,"sent_segments":r.get::<_,i64>(4)?,"sent_at":r.get::<_,String>(5)?,"updated_at":r.get::<_,f64>(6)?,"attempts":r.get::<_,i64>(7)?}))))?.collect::<rusqlite::Result<BTreeMap<i64,Value>>>()?;
    let mut st=db.prepare("SELECT key,coalesce(value,'') FROM kv WHERE key LIKE 'send_ledger%' OR key LIKE 'sent_answer_receipts:%' OR key LIKE 'delivery_pending:%' OR key LIKE 'delivery_confirmed:%' OR key LIKE 'delivery_retry:%' OR key LIKE 'delivered_before:%' OR key LIKE 'read_boundary:%' ORDER BY key")?;
    let kv = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                digest(r.get::<_, String>(1)?.as_bytes())[..16].to_string(),
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let pair = |sql| db.query_row(sql, [], |r| Ok([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?]));
    let [mc, mi] = pair("SELECT count(*),coalesce(max(id),0) FROM messages")?;
    let [sc, si] = pair(
        "SELECT count(*),coalesce(max(id),0) FROM messages WHERE side='right' AND role='self'",
    )?;
    let msgs = [mc, mi, sc, si];
    let events = pair("SELECT count(*),coalesce(max(id),0) FROM events")?;
    let signature = digest(
        database::legacy_json(
            &json!({"questions":qs,"kv_hashes":kv,"messages":msgs,"events":events}),
        )
        .as_bytes(),
    )[..20]
        .to_string();
    Ok(Snapshot {
        qs,
        kv,
        msgs,
        events,
        digest: signature,
    })
}
pub(super) fn compare(live: &Path, source: &Path) -> Result<Value> {
    let b = snapshot(source)?;
    if !live.is_file() {
        return Ok(
            json!({"identical":true,"has_irreversible_external_sends":false,"changes":[],"live_digest":null,"backup_digest":b.digest}),
        );
    }
    let l = snapshot(live)?;
    let mut changes = vec![];
    let mut irreversible = false;
    let new =
        l.qs.keys()
            .filter(|id| !b.qs.contains_key(*id))
            .collect::<Vec<_>>();
    if !new.is_empty() {
        changes.push(format!(
            "新增工单 {} 条（id 范围 {}..{}）",
            new.len(),
            new[0],
            new.last().unwrap()
        ));
        irreversible = new.iter().any(|id| {
            let v = &l.qs[id];
            v["sent_segments"].as_i64().unwrap_or(0) > 0
                || v["ack_state"] == "SENT"
                || v["status"] == "SENT"
        });
    }
    let gone = b.qs.keys().filter(|id| !l.qs.contains_key(*id)).count();
    if gone > 0 {
        changes.push(format!("线上缺失备份中工单 {gone} 条"));
    }
    let (mut status, mut sends, mut acks, mut meta) = (vec![], vec![], vec![], 0);
    for (id, now) in &l.qs {
        let Some(old) = b.qs.get(id) else {
            continue;
        };
        if old["status"] != now["status"] {
            status.push(format!(
                "#{id}:{}->{}",
                old["status"].as_str().unwrap(),
                now["status"].as_str().unwrap()
            ));
            irreversible |= matches!(now["status"].as_str(), Some("SENT" | "SENDING"));
        }
        if old["sent_segments"] != now["sent_segments"] || old["sent_at"] != now["sent_at"] {
            sends.push(format!(
                "#{id}:seg {}->{}",
                old["sent_segments"], now["sent_segments"]
            ));
            irreversible = true;
        }
        if old["ack_state"] != now["ack_state"] || old["ack_at"] != now["ack_at"] {
            acks.push(format!(
                "#{id}:ack {}->{}",
                old["ack_state"].as_str().unwrap(),
                now["ack_state"].as_str().unwrap()
            ));
            irreversible |= now["ack_state"] == "SENT" || old["ack_at"] != now["ack_at"];
        }
        if old["updated_at"] != now["updated_at"] || old["attempts"] != now["attempts"] {
            meta += 1;
        }
    }
    if meta > 0 && status.is_empty() && sends.is_empty() && acks.is_empty() {
        changes.push(format!("已有工单更新时间或重试次数变化（{meta} 条）"));
    }
    for (label, items) in [
        ("已有工单状态推进", status),
        ("已有工单分段发送进度变化", sends),
        ("已有工单“收到”状态变化", acks),
    ] {
        if !items.is_empty() {
            changes.push(format!(
                "{label}（{}{}）",
                items[..items.len().min(5)].join(", "),
                if items.len() > 5 { "…" } else { "" }
            ));
        }
    }
    let mut ledgers = vec![];
    let mut boundaries = 0;
    for key in l.kv.keys().chain(b.kv.keys()).collect::<BTreeSet<_>>() {
        if l.kv.get(key) == b.kv.get(key) {
            continue;
        }
        if key.starts_with("read_boundary:") {
            boundaries += 1;
        } else {
            ledgers.push(key);
            irreversible |= [
                "send_ledger",
                "sent_answer_receipts:",
                "delivery_confirmed:",
                "delivery_pending:",
                "delivered_before:",
            ]
            .iter()
            .any(|prefix| key.starts_with(prefix));
        }
    }
    if let Some(first) = ledgers.first() {
        changes.push(format!(
            "发送账本/回执/发送锁内容已变更（{} 项，如 {first}）",
            ledgers.len()
        ));
    }
    if boundaries > 0 {
        changes.push(format!(
            "群已读游标 read_boundary 已推进（{boundaries} 个群）"
        ));
    }
    if l.msgs[2..] != b.msgs[2..] {
        changes.push(format!(
            "已记录本账号群发送消息变化 (count {}->{}, max_id {}->{})",
            b.msgs[2], l.msgs[2], b.msgs[3], l.msgs[3]
        ));
        irreversible = true;
    }
    if l.msgs[..2] != b.msgs[..2] {
        changes.push(format!(
            "messages 表变化 (count {}->{}, max_id {}->{})",
            b.msgs[0], l.msgs[0], b.msgs[1], l.msgs[1]
        ));
    }
    if l.events != b.events {
        changes.push(format!(
            "events 表变化 (count {}->{}, max_id {}->{})",
            b.events[0], l.events[0], b.events[1], l.events[1]
        ));
    }
    Ok(
        json!({"identical":changes.is_empty()&&l.digest==b.digest,"has_irreversible_external_sends":irreversible,"changes":changes,"live_digest":l.digest,"backup_digest":b.digest}),
    )
}
pub(super) fn restore_guard(
    live: &Path,
    source: &Path,
    auth: Option<&str>,
    ack: bool,
) -> Result<Value> {
    let info = inspect_database(source)?;
    ensure!(
        info["integrity"] == "ok" && array(&info["ledger_errors"]).is_empty(),
        "备份数据库校验失败，拒绝恢复"
    );
    let token = auth.unwrap_or_default().trim();
    ensure!(
        token.chars().count() >= 8,
        "数据库覆写必须提供独立授权凭据 --disaster-restore-auth（至少8字符）"
    );
    let diff = compare(live, source)?;
    if diff["identical"] != true && !ack {
        let why = if diff["has_irreversible_external_sends"] == true {
            "检测到已产生的不可逆外部群消息/发送状态变化"
        } else {
            "检测到线上数据库状态与备份存在差异"
        };
        bail!(
            "{why}（{}）。必须同时提供独立授权及 --acknowledge-irreversible-external-sends",
            diff["changes"]
        );
    }
    Ok(
        json!({"authorized_disaster_restore":true,"disaster_restore_auth":token,"acknowledged_irreversible_sends":ack,"state_diff":diff}),
    )
}
pub(super) fn restore(home: &Path, source: &Path, auth: Option<&str>, ack: bool) -> Result<Value> {
    let live = home.join("autopilot.db");
    ensure!(
        !live.exists() || live.canonicalize()? != source.canonicalize()?,
        "恢复源和目标相同"
    );
    let guard = restore_guard(&live, source, auth, ack)?;
    let label = format!("{}-{}", stamp(), Utc::now().timestamp_subsec_nanos());
    let pre = live
        .is_file()
        .then(|| home.join(format!("autopilot.db.pre-rollback-{label}")));
    let pre_sha = pre
        .as_ref()
        .map(|p| database::backup_db(&live, p))
        .transpose()?;
    let staging = tempfile::Builder::new()
        .prefix(".aa-db-recovery-")
        .tempdir_in(home)?;
    let ready = staging.path().join("restore.db");
    if fs::metadata(database::sidecar(source, "-wal")).is_ok_and(|m| m.len() > 0) {
        database::backup_db(source, &ready)?;
    } else {
        fs::copy(source, &ready)?;
    }
    let final_guard = restore_guard(&live, &ready, auth, ack)?;
    ensure!(final_guard == guard, "恢复准备期间数据库状态变化，请重试");
    for suffix in ["-wal", "-shm"] {
        let file = database::sidecar(&live, suffix);
        if file.exists() {
            fs::remove_file(file)?;
        }
    }
    let old = staging.path().join("previous.db");
    if live.is_file() {
        fs::rename(&live, &old)?;
    }
    let write_restore = (|| -> Result<String> {
        fs::rename(&ready, &live)?;
        ensure!(
            inspect_database(&live)?["integrity"] == "ok",
            "数据库恢复后完整性校验失败"
        );
        hash_file(&live)
    })();
    let restored = match write_restore {
        Ok(sha) => sha,
        Err(e) => {
            if let Some(p) = &pre {
                if live.exists() {
                    fs::rename(&live, staging.path().join("failed.db"))?;
                }
                fs::copy(p, &live)?;
            }
            return Err(e);
        }
    };
    let audit = home.join(format!("disaster-restore-audit-{label}.json"));
    write_json(
        &audit,
        &json!({"restored_at":utc_now(),"disaster_restore_auth":guard["disaster_restore_auth"],"acknowledged_irreversible_sends":ack,"pre_rollback_backup":pre,"pre_rollback_sha256":pre_sha,"restored_from":source,"restored_sha256":restored,"state_diff":guard["state_diff"]}),
    )?;
    Ok(
        json!({"pre_rollback_backup":pre,"audit_receipt":audit,"restored_sha256":restored,"guard":guard}),
    )
}
fn manifest(dir: &Path) -> Result<Value> {
    let p = dir.join("release-manifest.json");
    if p.is_file() {
        read_json(&p)
    } else {
        Ok(Value::Null)
    }
}
pub(super) fn rollback(a: &Rollback) -> Result<Value> {
    let _deployment = service::deployment_guard(&a.home, a.confirm_rollback)?;
    let src = package::backup_install(&a.backup_dir);
    let cur = manifest(&a.install_dir)?;
    let target = package::rollback_identity(&src)?;
    let incompatible = schema_guard(&cur, &target, a.restore_db.as_deref())?;
    let guard = a
        .restore_db
        .as_ref()
        .map(|p| {
            restore_guard(
                &a.home.join("autopilot.db"),
                p,
                a.disaster_restore_auth.as_deref(),
                a.acknowledge_irreversible_external_sends,
            )
        })
        .transpose()?;
    if !a.confirm_rollback {
        return Ok(
            json!({"dry_run":true,"resolved_backup_install_dir":src,"schema_incompatible":incompatible,"database_policy":if guard.is_some(){"disaster_restore_authorized"}else{"preserved_live_db_default"},"db_restore_guard":guard,"message":"回滚安全检查通过；正常回滚保留最新数据库仅回退兼容程序，传 --confirm-rollback 执行（需先停止运行中服务）"}),
        );
    }
    ensure!(
        !service::port_open(a.port),
        "检测到服务端口 {} 仍在监听，禁止运行中回滚",
        a.port
    );
    ensure!(
        service::unlocked(
            &a.install_dir
                .join(cur["binary"].as_str().unwrap_or("AnswerAutopilot.exe")),
            10
        ),
        "程序文件仍被锁定"
    );
    let prior = sibling(&a.install_dir, "pre-rollback")?;
    ensure!(src.is_dir(), "备份安装目录不存在: {}", src.display());
    let parent = a
        .install_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    let ready = staging.path().join("new");
    package::copy_tree(&src, &ready)?;
    ensure!(
        package::rollback_identity(&ready)? == target,
        "回滚源复制期间发生变化"
    );
    if a.install_dir.exists() {
        fs::rename(&a.install_dir, &prior)?;
    }
    let outcome = (|| -> Result<_> {
        fs::rename(ready, &a.install_dir)?;
        a.restore_db
            .as_ref()
            .map(|p| {
                restore(
                    &a.home,
                    p,
                    a.disaster_restore_auth.as_deref(),
                    a.acknowledge_irreversible_external_sends,
                )
            })
            .transpose()
    })();
    let restored = match outcome {
        Ok(v) => v,
        Err(e) => {
            if prior.is_dir() {
                if a.install_dir.exists() {
                    fs::rename(&a.install_dir, staging.path().join("failed"))?;
                }
                fs::rename(prior, &a.install_dir)?;
            }
            return Err(e);
        }
    };
    Ok(
        json!({"rolled_back":true,"restored_from":src,"database_policy":if restored.is_some(){"disaster_restore_executed"}else{"preserved_live_db_default"},"restored_db":restored}),
    )
}
