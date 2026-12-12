use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

fn package_at(root: &Path) -> Result<PathBuf> {
    let fake = root.join("source.exe");
    fs::write(&fake, b"invalid executable for synthetic update")?;
    let gate = root.join("pass.json");
    write_json(
        &gate,
        &json!({"passed":true,"tier":"L2","git_sha":"aaa","version":"1.0","git_dirty":false}),
    )?;
    let pkg = root.join("package");
    package::assemble(
        &package::PackageArgs {
            binary: fake,
            out_dir: pkg.clone(),
            runtime_root: None,
            test_report: Some(gate),
            allow_unverified_dev: false,
            irreversible_schema: false,
        },
        &json!({"version":"1.0","git_sha":"aaa","git_dirty":false}),
        false,
    )?;
    Ok(pkg)
}
fn setup_update(root: &Path, port: u16) -> Result<Update> {
    let home = root.join("home");
    rehearsal::seed(&home)?;
    rusqlite::Connection::open(home.join("autopilot.db"))?
        .execute("UPDATE questions SET status='SENT'", [])?;
    let install = root.join("install");
    fs::create_dir(&install)?;
    fs::write(install.join("AnswerAutopilot.exe"), b"v1")?;
    Ok(Update {
        package: package_at(root)?,
        home,
        install_dir: install,
        backup_root: root.join("backup"),
        port,
        allow_during_duty: true,
        confirm_deploy: true,
    })
}
#[test]
fn confirmed_update_and_rollback_share_the_service_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = setup_update(root.path(), 0)?;
    let path = a.home.join("service-update.lock");
    let mut rollback = recovery::Rollback {
        backup_dir: root.path().join("missing"),
        home: a.home.clone(),
        install_dir: a.install_dir.clone(),
        port: 0,
        restore_db: None,
        disaster_restore_auth: None,
        acknowledge_irreversible_external_sends: false,
        confirm_rollback: false,
    };
    a.confirm_deploy = false;
    assert_eq!(update(&a)?.1["dry_run"], true);
    let missing_source = recovery::rollback(&rollback).unwrap_err().to_string();
    assert!(missing_source.contains("回滚源缺少正式清单"));
    assert!(!path.exists());

    let held = deployment_guard(&a.home, true)?.unwrap();
    assert!(path.is_file());
    assert_eq!(update(&a)?.1["dry_run"], true);
    a.confirm_deploy = true;
    rollback.confirm_rollback = true;
    for err in [
        update(&a).unwrap_err(),
        recovery::rollback(&rollback).unwrap_err(),
    ] {
        assert!(err.to_string().contains("服务更新或回滚正在进行"), "{err}");
    }
    assert!(!a.backup_root.exists());
    drop(held);
    assert_eq!(
        recovery::rollback(&rollback).unwrap_err().to_string(),
        missing_source
    );
    assert!(deployment_guard(&a.home, true)?.is_some());
    Ok(())
}
#[test]
fn handoff_compares_receipt_contents_groups_and_configuration_to_backup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    rehearsal::seed(&home)?;
    let path = home.join("autopilot.db");
    let db = rusqlite::Connection::open(&path)?;
    let receipts = [
        (
            "send_ledger:测试",
            r#"[{"id":1,"text":"原段"}]"#,
            r#"[{"id":1,"text":"改段"}]"#,
        ),
        (
            "sent_answer_receipts:测试:1",
            r#"[{"id":1,"index":0}]"#,
            r#"[{"id":1,"index":1}]"#,
        ),
        ("delivery_confirmed:1", r#"{"index":1}"#, r#"{"index":2}"#),
        ("delivered_before:1", r#""原段""#, r#""改段""#),
    ];
    for (key, original, _) in receipts {
        db.execute(
            "INSERT OR REPLACE INTO kv(key,value) VALUES(?,?)",
            [key, original],
        )?;
    }
    let checkpoint = root.path().join("snapshot.db");
    database::backup_db(&path, &checkpoint)?;
    let expected = inspect_database(&checkpoint)?;
    let pre = json!({"config_sha256":config_hash(&home)?,"database":expected});
    let verify = || check_handoff(&home, &pre, Some(&expected["delivery_receipts_sha256"]));
    verify()?;
    for (key, original, changed) in receipts {
        db.execute("UPDATE kv SET value=? WHERE key=?", [changed, key])?;
        assert!(verify().is_err(), "{key} changed");
        db.execute("DELETE FROM kv WHERE key=?", [key])?;
        assert!(verify().is_err(), "{key} missing");
        db.execute("INSERT INTO kv(key,value) VALUES(?,?)", [key, original])?;
    }
    db.execute("UPDATE kv SET value=' [ { \"text\": \"原段\", \"id\": 1 } ] ' WHERE key='send_ledger:测试'",[])?;
    verify()?;
    db.execute("UPDATE groups SET enabled=0", [])?;
    assert!(verify().is_err());
    db.execute("UPDATE groups SET enabled=1", [])?;
    fs::write(home.join("config.json"), "{}")?;
    assert!(verify().is_err());
    Ok(())
}
#[test]
fn late_work_resumes_original_worker_without_stopping_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let a = setup_update(root.path(), listener.local_addr()?.port())?;
    let home = a.home.clone();
    let db = home.join("autopilot.db");
    listener.set_nonblocking(true)?;
    let server = thread::spawn(move || -> Result<Vec<String>> {
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut history = vec![];
        let mut paused = false;
        while Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(x) => x,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            // On Windows an accepted socket inherits the listener's non-blocking mode, so a
            // request that has not arrived yet failed the read with os error 10035 under load.
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut input = BufReader::new(&mut stream);
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                continue;
            }
            let path = line
                .split_whitespace()
                .nth(1)
                .context("request path")?
                .to_owned();
            let mut size = 0;
            loop {
                line.clear();
                if input.read_line(&mut line)? == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    size = v.trim().parse()?;
                }
            }
            let mut body = vec![0; size];
            input.read_exact(&mut body)?;
            let doc = if path == "/api/pause" {
                // Both the initial pause and error recovery must still be fenced.
                assert!(matches!(
                    fs::File::open(home.join("service-update.lock"))?.try_lock(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                paused = serde_json::from_slice::<Value>(&body)?["paused"] == true;
                if paused {
                    rusqlite::Connection::open(&db)?.execute_batch(
                        "BEGIN;
                        INSERT INTO kv(key,value) VALUES('delivery_confirmed:1','1');
                        UPDATE questions SET status='SENDING';
                        COMMIT;",
                    )?;
                }
                history.push(format!("pause={paused}"));
                json!({})
            } else {
                history.push(path);
                json!({"paused":paused,"service":{"pid":42,"worker_alive":true}})
            };
            let bytes = serde_json::to_vec(&doc)?;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )?;
            stream.write_all(&bytes)?;
            if history.last().is_some_and(|s| s == "pause=false") {
                break;
            }
        }
        Ok(history)
    });
    let result = update_with_pause_timeout(&a, Duration::ZERO)?;
    let history = server.join().expect("synthetic API")?;
    assert_eq!(result.0, 1);
    assert_eq!(
        result.1["restored_unpaused"], true,
        "{result:?} {history:?}"
    );
    assert_eq!(
        history,
        [
            "/api/overview",
            "pause=true",
            "/api/overview",
            "/api/overview",
            "pause=false"
        ]
    );
    assert!(!a.backup_root.exists());
    Ok(())
}
#[test]
fn invalid_new_binary_is_quarantined_and_old_install_is_restored() -> Result<()> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let a = setup_update(root.path(), listener.local_addr()?.port())?;
    drop(listener);
    let result = update(&a)?;
    assert!(deployment_guard(&a.home, true)?.is_some());
    assert_eq!(result.0, 1);
    assert_eq!(result.1["rolled_back"], true);
    assert_eq!(fs::read(a.install_dir.join("AnswerAutopilot.exe"))?, b"v1");
    assert!(fs::read_dir(root.path())?.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("install.failed-")
    }));
    assert_eq!(
        inspect_database(&a.home.join("autopilot.db"))?["sent_questions_count"],
        1
    );
    Ok(())
}
