use super::*;
use anyhow::ensure;
use rusqlite::{Connection, params};

pub(super) fn seed(home: &Path) -> Result<()> {
    fs::create_dir_all(home)?;
    let db = Connection::open(home.join("autopilot.db"))?;
    db.execute_batch(include_str!("../../../../rust/src/schema.sql"))?;
    db.execute("INSERT INTO groups(name,enabled) VALUES('测试',1)", [])?;
    db.execute("INSERT INTO questions(id,group_name,student,status,created_at,updated_at,sent_segments) VALUES(1,'测试','学生甲','SENDING','2026-12-01T10:00:00+09:00',1000.0,1)",[])?;
    db.execute(
        "INSERT INTO kv(key,value) VALUES('send_ledger:测试',?)",
        params![
            json!([{"id":1,"question_id":1,"index":0,"kind":"answer","text":"段1"}]).to_string()
        ],
    )?;
    write_json(
        &home.join("config.json"),
        &json!({"groups":["测试"],"duty_hours":""}),
    )?;
    Ok(())
}
fn args(bin: &Path, out: &Path, report: Option<&Path>, dev: bool) -> package::PackageArgs {
    package::PackageArgs {
        binary: bin.into(),
        out_dir: out.into(),
        runtime_root: None,
        test_report: report.map(Into::into),
        allow_unverified_dev: dev,
        irreversible_schema: false,
    }
}
pub(super) fn exercise() -> Result<Value> {
    let tmp = tempfile::Builder::new()
        .prefix("aa-ops-rehearsal-")
        .tempdir()?;
    let root = tmp.path();
    let home = root.join("home");
    let install = root.join("install");
    let dbfile = home.join("autopilot.db");
    seed(&home)?;
    let mut checks = vec![];
    let pre = database::preflight(&home, Some(&install), true)?;
    ensure!(
        pre["ready"] == false
            && array(&pre["blockers"])
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains("在途工单"))),
        "忙碌实例预检未拦截"
    );
    checks.push("preflight_blocks_in_flight_ticket");
    Connection::open(&dbfile)?.execute("UPDATE questions SET status='SENT' WHERE id=1", [])?;
    ensure!(
        database::preflight(&home, Some(&install), true)?["ready"] == true,
        "空闲实例预检失败"
    );
    checks.push("preflight_passes_when_idle");
    let report = root.join("gate-pass.json");
    write_json(
        &report,
        &json!({"tier":"L2","automated_passed":true,"passed":true,"git_sha":"deadbeef1234","version":"1.1.0","git_dirty":false}),
    )?;
    let v1 = root.join("v1.exe");
    fs::write(&v1, b"MOCK-RUST-BIN-V1")?;
    let clean = json!({"version":"1.1.0","git_sha":"deadbeef1234","git_dirty":false});
    let dirty = json!({"version":"1.1.0","git_sha":"deadbeef1234","git_dirty":true});
    ensure!(
        package::assemble(
            &args(&v1, &root.join("dirty-rejected"), Some(&report), false),
            &dirty,
            false
        )
        .is_err()
    );
    checks.push("dirty_tree_refused_for_formal_package");
    let dev = root.join("dev");
    let m = package::assemble(&args(&v1, &dev, None, true), &dirty, false)?;
    ensure!(
        m["dev_only"] == true
            && m["git_dirty"] == true
            && m["display_version"]
                .as_str()
                .context("display_version")?
                .contains("-dirty")
            && fs::read_to_string(dev.join("BUILD.txt"))?.contains("-dirty")
    );
    checks.push("dev_package_marks_dirty_in_build_txt");
    let p1 = root.join("pkg1");
    let mf1 = package::assemble(&args(&v1, &p1, Some(&report), false), &clean, false)?;
    ensure!(mf1["dev_only"] == false && package::verify(&p1)? == mf1);
    package::copy_tree(&p1, &install)?;
    checks.push("package_manifest_and_quality_gate");
    let tampered = root.join("tampered");
    package::copy_tree(&p1, &tampered)?;
    fs::write(tampered.join(mf1["binary"].as_str().unwrap()), b"TAMPERED")?;
    ensure!(package::verify(&tampered).is_err());
    checks.push("tampered_package_rejected");
    let backup = package::backup(&home, &install, &root.join("backups"))?;
    let install_backup = Path::new(
        backup["install_backup"]
            .as_str()
            .context("install_backup")?,
    );
    ensure!(package::backup_install(install_backup.parent().unwrap()) == install_backup);
    let bak = Path::new(backup["db_backup"].as_str().context("db_backup")?);
    checks.push("online_sqlite_backup_and_layout_resolution");
    let v2 = root.join("v2.exe");
    fs::write(&v2, b"MOCK-RUST-BIN-V2")?;
    let p2 = root.join("pkg2");
    let mf2 = package::assemble(&args(&v2, &p2, Some(&report), false), &clean, false)?;
    ensure!(package::verify(&p2)? == mf2);
    let rb = root.join("install.rollback-v1");
    let failed = root.join("install.failed-v2");
    fs::rename(&install, &rb)?;
    package::copy_tree(&p2, &install)?;
    fs::rename(&install, &failed)?;
    fs::rename(rb, &install)?;
    ensure!(
        package::verify(&failed)?["binary_sha256"] == mf2["binary_sha256"]
            && package::verify(&install)?["binary_sha256"] == mf1["binary_sha256"]
            && inspect_database(&dbfile)?["integrity"] == "ok"
    );
    checks.push("failed_update_quarantined_and_v1_restored_keeping_live_db");
    let mut v3 = mf2;
    v3["schema_version"] = json!(2);
    v3["irreversible_schema_migration"] = json!(true);
    ensure!(
        recovery::schema_guard(&v3, &mf1, None).is_err()
            && recovery::schema_guard(&v3, &mf1, Some(bak))?
    );
    checks.push("irreversible_schema_rollback_guard_enforced");
    ensure!(
        recovery::restore_guard(&dbfile, bak, Some("INC-REHEARSAL-001"), false)?["state_diff"]["identical"]
            == true
    );
    {
        let db = Connection::open(&dbfile)?;
        db.execute(
            "UPDATE questions SET sent_segments=2,ack_state='SENT',ack_at=1500.0 WHERE id=1",
            [],
        )?;
        db.execute(
            "UPDATE kv SET value=? WHERE key='send_ledger:测试'",
            params![
                json!([{"id":1,"question_id":1,"index":1,"kind":"answer","text":"段2已发"}])
                    .to_string()
            ],
        )?;
    }
    fs::write(database::sidecar(&dbfile, "-wal"), b"STALE-WAL-BYTES")?;
    fs::write(database::sidecar(&dbfile, "-shm"), b"STALE-SHM-BYTES")?;
    ensure!(recovery::restore(&home, bak, None, false).is_err());
    let denied = recovery::restore(&home, bak, Some("INC-REHEARSAL-001"), false).unwrap_err();
    ensure!(
        denied.to_string().contains("不可逆"),
        "错误的灾备拦截原因: {denied}"
    );
    let dr = recovery::restore(&home, bak, Some("INC-REHEARSAL-001"), true)?;
    ensure!(
        dr["guard"]["authorized_disaster_restore"] == true
            && dr["guard"]["state_diff"]["has_irreversible_external_sends"] == true
    );
    for key in ["pre_rollback_backup", "audit_receipt"] {
        ensure!(Path::new(dr[key].as_str().context("灾备记录缺失")?).is_file());
    }
    ensure!(
        !database::sidecar(&dbfile, "-wal").exists()
            && !database::sidecar(&dbfile, "-shm").exists()
            && hash_file(&dbfile)? == backup["db_sha256"].as_str().unwrap()
    );
    checks.push("deep_state_diff_blocks_same_id_or_ledger_mutation_until_disaster_auth");
    Ok(json!({"rehearsal_passed":true,"checks":checks}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_gate_is_bound_to_commit_and_unrelated_output_is_preserved() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let r = tmp.path();
        let bin = r.join("mock.exe");
        fs::write(&bin, b"stub")?;
        let gate = r.join("gate.json");
        let pkg = r.join("package");
        let repo = json!({"version":"1.2","git_sha":"abc1234","git_dirty":false});
        let a = args(&bin, &pkg, Some(&gate), false);
        for (tier, sha, version, dirty) in [
            ("L1", "abc1234", "1.2", false),
            ("L3", "faded00", "1.2", false),
            ("L3", "abc1234", "1.1", false),
            ("L2", "abc1234", "1.2", true),
        ] {
            write_json(
                &gate,
                &json!({"passed":true,"tier":tier,"version":version,"git_sha":sha,"git_dirty":dirty}),
            )?;
            ensure!(package::assemble(&a, &repo, false).is_err());
            ensure!(!pkg.exists());
        }
        write_json(
            &gate,
            &json!({"automated_passed":true,"tier":"L3","git_sha":"abc1234","version":"1.2","git_dirty":false}),
        )?;
        fs::create_dir(&pkg)?;
        let note = pkg.join("note.txt");
        fs::write(&note, b"keep me")?;
        ensure!(package::assemble(&a, &repo, false).is_err());
        assert_eq!(fs::read(&note)?, b"keep me");
        fs::remove_file(note)?;
        package::assemble(&a, &repo, false)?;
        fs::write(&bin, b"v2")?;
        let new = package::assemble(&a, &repo, false)?;
        ensure!(package::verify(&pkg)? == new);
        Ok(())
    }
    #[test]
    fn rollback_refuses_unrelated_backup_and_accepts_historical_build_format() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let r = tmp.path();
        let ordinary = r.join("ordinary");
        fs::create_dir(&ordinary)?;
        fs::write(ordinary.join("file.txt"), b"ordinary")?;
        let install = r.join("installed");
        fs::create_dir(&install)?;
        fs::write(install.join("existing.txt"), b"retain")?;
        let args = recovery::Rollback {
            backup_dir: ordinary.clone(),
            home: r.join("home"),
            install_dir: install.clone(),
            port: 0,
            restore_db: None,
            disaster_restore_auth: None,
            acknowledge_irreversible_external_sends: false,
            confirm_rollback: true,
        };
        fs::create_dir(&args.home)?;
        let err = recovery::rollback(&args).unwrap_err();
        ensure!(err.to_string().contains("回滚源缺少正式清单"), "{err}");
        assert_eq!(fs::read(install.join("existing.txt"))?, b"retain");
        let source = r.join("fixture.rs");
        fs::write(
            &source,
            r##"fn main() { if std::env::args().nth(1).as_deref()==Some("version") { println!("{}",r#"{"version":"1.0.0","git_sha":"28c8360a1111","git_dirty":false,"schema_version":1}"#); } }"##,
        )?;
        let suffix = if cfg!(windows) {
            "AnswerAutopilot.exe"
        } else {
            "AnswerAutopilot"
        };
        let mut compiler =
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        if cfg!(all(windows, target_arch = "x86_64"))
            && let Some(linker) = std::env::var_os("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER")
        {
            let mut option = std::ffi::OsString::from("linker=");
            option.push(linker);
            compiler.arg("-C").arg(option);
        }
        let result = compiler
            .arg(&source)
            .arg("-o")
            .arg(ordinary.join(suffix))
            .output()?;
        ensure!(
            result.status.success(),
            "synthetic binary: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        fs::write(
            ordinary.join("BUILD.txt"),
            "28c8360 Rust 2026-12-02T00:52:17+09:00\n",
        )?;
        ensure!(package::rollback_identity(&ordinary)?["git_sha"] == "28c8360a1111");
        fs::write(
            ordinary.join("BUILD.txt"),
            "1.0.0 (abcdef0) Rust 2026-12-02T00:52:17+09:00\n",
        )?;
        ensure!(package::rollback_identity(&ordinary).is_err());
        Ok(())
    }
    #[test]
    fn isolated_rehearsal_exercises_ten_release_guards() -> Result<()> {
        ensure!(array(&exercise()?["checks"]).len() == 10);
        Ok(())
    }
    #[test]
    fn package_refuses_failed_gate_and_verifies_actual_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let bin = root.join("app.exe");
        fs::write(&bin, b"mock")?;
        let repo = json!({"version":"1.0","git_sha":"abc","git_dirty":false});
        let gate = root.join("gate.json");
        write_json(&gate, &json!({"passed":true,"automated_passed":false}))?;
        ensure!(
            package::assemble(
                &args(&bin, &root.join("pkg"), Some(&gate), false),
                &repo,
                false
            )
            .is_err()
        );
        let rt = root.join("runtime");
        let assets = rt.join("_internal/rapidocr/models");
        fs::create_dir_all(&assets)?;
        fs::write(assets.join("private.key"), b"synthetic")?;
        let mut a = args(&bin, &root.join("pkg"), None, true);
        a.runtime_root = Some(rt);
        ensure!(package::assemble(&a, &repo, false).is_err());
        Ok(())
    }
    #[test]
    fn detects_rolling_ledger_and_boundary_changes_without_new_ids() -> Result<()> {
        let dir = tempfile::tempdir()?;
        seed(dir.path())?;
        let db = dir.path().join("autopilot.db");
        let bak = dir.path().join("backup.db");
        let conn = Connection::open(&db)?;
        conn.execute(
            "INSERT INTO kv(key,value) VALUES('read_boundary:测试','old')",
            [],
        )?;
        database::backup_db(&db, &bak)?;
        conn.execute(
            "UPDATE kv SET value='new' WHERE key='read_boundary:测试'",
            [],
        )?;
        let boundary = recovery::compare(&db, &bak)?;
        ensure!(
            boundary["identical"] == false && boundary["has_irreversible_external_sends"] == false
        );
        conn.execute(
            "UPDATE kv SET value=? WHERE key='send_ledger:测试'",
            params![json!([{"id":1,"index":2}]).to_string()],
        )?;
        ensure!(recovery::compare(&db, &bak)?["has_irreversible_external_sends"] == true);
        ensure!(recovery::restore_guard(&db, &bak, Some("INC-000001"), false).is_err());
        Ok(())
    }
}
