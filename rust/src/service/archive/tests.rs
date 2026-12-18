use super::*;
use crate::store::Store;

fn sample_archive() -> (tempfile::TempDir, Settings, Store, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("fixture");
    let mut cfg = Settings::load(home.path());
    cfg.values["archive_repo_dir"] = json!(repo);
    cfg.values["archive_remote"] = json!("");
    cfg.values["archive_push"] = json!(false);
    cfg.values["archive_anonymize"] = json!(true);
    cfg.values["archive_include_images"] = json!(false);
    let db = Store::open(&home.path().join("fixture.db")).unwrap();
    ensure(&repo, "").unwrap();
    let hooks = home.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    for (key, value) in [
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("commit.gpgSign", "false"),
        ("user.useConfigOnly", "true"),
        ("user.name", "Fixture Keeper"),
        ("user.email", "fixture@example.invalid"),
    ] {
        git(&repo, &["config", "--local", key, value], true).unwrap();
    }
    write(&repo.join("seed.txt"), "tracked").unwrap();
    git(&repo, &["add", "seed.txt"], true).unwrap();
    git(&repo, &["commit", "-m", "fixture"], true).unwrap();
    db.connection().execute("INSERT INTO questions(id,status,student,group_name,created_at,kind,answer) VALUES(11,'SENT','合成甲','合成群','2026-01-02T08:00:00+09:00','阅读','synthetic answer')",[]).unwrap();
    db.connection().execute("INSERT INTO messages(group_name,role,question_id,kind,text) VALUES('合成群','student',11,'text','synthetic question')",[]).unwrap();
    (home, cfg, db, repo)
}
fn archive_once(cfg: &Settings, db: &Connection) -> Result<Value, String> {
    run_with_model(cfg, db, false, &mut |_, _, _, _| {
        Err("offline fixture".into())
    })
}
fn no_new_material(cfg: &Settings, db: &Connection) -> Result<Value, String> {
    run_with_model(cfg, db, false, &mut |_, _, _, _| {
        panic!("recovery must reuse archived material")
    })
}
fn fail_commit(repo: &Path, cfg: &Settings, db: &Connection) {
    git(repo, &["config", "commit.gpgSign", "true"], true).unwrap();
    git(
        repo,
        &[
            "config",
            "gpg.program",
            repo.join("missing-signing-command").to_str().unwrap(),
        ],
        true,
    )
    .unwrap();
    assert!(archive_once(cfg, db).unwrap_err().contains("commit"));
    assert!(kv(db, "archive:last_id").unwrap().is_none());
    git(repo, &["config", "commit.gpgSign", "false"], true).unwrap();
}

#[test]
fn fs_infra_045_archive_identity_is_local_to_the_commit_process() {
    let (_home, cfg, store, repo) = sample_archive();
    for key in ["user.name", "user.email"] {
        git(&repo, &["config", "--local", key, ""], true).unwrap();
    }
    let config = fs::read(repo.join(".git/config")).unwrap();
    let result = archive_once(&cfg, store.connection()).unwrap();
    assert_eq!(result["committed"], true);
    assert_eq!(config, fs::read(repo.join(".git/config")).unwrap());
    let author = git(&repo, &["log", "-1", "--format=%an|%ae|%cn|%ce"], true).unwrap();
    assert_eq!(
        author,
        "Answer Autopilot|archive-bot@example.invalid|Answer Autopilot|archive-bot@example.invalid"
    );
}
#[test]
fn fs_infra_046_failed_commit_is_recovered_once_without_new_material() {
    for legacy in [false, true] {
        let (_home, cfg, store, repo) = sample_archive();
        let db = store.connection();
        fail_commit(&repo, &cfg, db);
        let csv = fs::read(repo.join("pain-points.csv")).unwrap();
        if legacy {
            db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
                .unwrap();
            put(
                db,
                "archive:last_run",
                &json!({"error":"git commit 失败：Author identity unknown","at":now()}),
            )
            .unwrap();
        }
        let result = no_new_material(&cfg, db).unwrap();
        assert_eq!(result["committed"], true, "legacy={legacy}");
        assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%an|%ae"], true).unwrap(),
            "Fixture Keeper|fixture@example.invalid"
        );
        assert_eq!(no_new_material(&cfg, db).unwrap()["committed"], false);
        assert_eq!(
            git(&repo, &["rev-list", "--count", "HEAD"], true).unwrap(),
            "2"
        );
        assert_eq!(csv, fs::read(repo.join("pain-points.csv")).unwrap());
        let side = read(&repo.join("2026-01-02/合成群/q11-阅读.json"));
        assert_eq!(list(&side, "occurrences").len(), 1);
        assert_ne!(side["entry"]["student"], "合成甲");
    }
}
#[test]
fn fs_infra_047_archive_commit_does_not_take_other_worktree_changes() {
    let (_home, cfg, store, repo) = sample_archive();
    write(&repo.join("notes.txt"), "personal staged file").unwrap();
    git(&repo, &["add", "notes.txt"], true).unwrap();
    write(&repo.join("separate.txt"), "personal untracked file").unwrap();
    fs::remove_file(repo.join("seed.txt")).unwrap();
    let result = archive_once(&cfg, store.connection()).unwrap();
    assert_eq!(result["committed"], true);
    let files = git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"], true).unwrap();
    assert!(files.contains("seed.txt") && files.contains("index.json"));
    assert!(!files.contains("notes.txt") && !files.contains("separate.txt"));
    assert_eq!(
        git(&repo, &["diff", "--name-only", "--cached"], true).unwrap(),
        "notes.txt"
    );
    assert!(!repo.join("seed.txt").exists());
}
#[test]
fn fs_infra_048_archive_collection_excludes_grading_before_applying_limit() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open(&home.path().join("fixture.db")).unwrap();
    let db = store.connection();
    for (i, k) in [(1, "请先批改"), (2, "请先批改"), (3, "阅读"), (4, "写作")] {
        db.execute("INSERT INTO questions(id,group_name,student,status,kind) VALUES(?, 'group','student','SENT',?)",params![i,k]).unwrap();
    }
    let open = BTreeSet::from([4]);
    for (after, archived) in [(0, None), (4, Some(&open))] {
        let selected = collect(db, after, archived, 1).unwrap();
        assert_eq!(selected.iter().map(id).collect::<Vec<_>>(), [3]);
    }
}
#[test]
fn fs_infra_049_resume_after_commit_but_before_archive_cursor_update() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute_batch("CREATE TRIGGER stop_cursor BEFORE INSERT ON kv WHEN NEW.key='archive:last_id' BEGIN SELECT RAISE(ABORT,'synthetic cursor failure'); END;").unwrap();
    assert!(
        archive_once(&cfg, db)
            .unwrap_err()
            .contains("synthetic cursor failure")
    );
    let head = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    db.execute_batch("DROP TRIGGER stop_cursor").unwrap();
    no_new_material(&cfg, db).unwrap();
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), head);
}
#[test]
fn fs_infra_050_retry_does_not_commit_or_overwrite_user_edits() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    fail_commit(&repo, &cfg, db);
    let saved = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    let path = repo.join("README.md");
    write(&path, "changed by fixture owner").unwrap();
    assert!(no_new_material(&cfg, db).is_err());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "changed by fixture owner"
    );
    assert!(kv(db, "archive:last_id").unwrap().is_none());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), saved);
}

#[test]
fn fs_infra_051_brackets_and_partial_identity_do_not_change_archive_scope() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute("UPDATE questions SET group_name='[AB] 归档组'", [])
        .unwrap();
    git(&repo, &["config", "--local", "user.email", ""], true).unwrap();
    let extra = repo.join("2026-01-02/A 归档组/q11-阅读.md");
    write(&extra, "untracked nearby file").unwrap();
    archive_once(&cfg, db).unwrap();
    let files = git(&repo, &["ls-tree", "-r", "--name-only", "-z", "HEAD"], true).unwrap();
    assert!(files.contains("2026-01-02/[AB] 归档组/q11-阅读.md"));
    assert!(!files.contains("2026-01-02/A 归档组/q11-阅读.md"));
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%an|%ae"], true).unwrap(),
        "Fixture Keeper|archive-bot@example.invalid"
    );
    assert_eq!(fs::read_to_string(extra).unwrap(), "untracked nearby file");
}

#[test]
fn fs_infra_052_failed_journal_write_leaves_the_archive_retryable() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute_batch("CREATE TRIGGER stop_journal BEFORE INSERT ON kv WHEN NEW.key='archive:pending_git' BEGIN SELECT RAISE(ABORT,'synthetic journal failure'); END;").unwrap();
    assert!(
        archive_once(&cfg, db)
            .unwrap_err()
            .contains("synthetic journal failure")
    );
    assert!(!repo.join("index.json").exists());
    assert!(!repo.join("pain-points.csv").exists());
    assert!(
        git(&repo, &["status", "--porcelain"], true)
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER stop_journal").unwrap();
    assert_eq!(archive_once(&cfg, db).unwrap()["count"], 1);
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
}

#[test]
fn fs_infra_053_manual_target_and_incomplete_legacy_evidence_are_preserved() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    let path = repo.join("2026-01-02/合成群/q11-阅读.json");
    write(&path, "manually created").unwrap();
    assert!(archive_once(&cfg, db).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "manually created");
    assert!(
        git(&repo, &["diff", "--cached", "--name-only"], true)
            .unwrap()
            .is_empty()
    );
    fs::remove_file(&path).unwrap();
    fail_commit(&repo, &cfg, db);
    db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let mut v = read(&path);
    v["entry"]["answer"] = json!("fixture owner edit");
    write_json(&path, &v).unwrap();
    git(&repo, &["add", "--", &path.to_string_lossy()], true).unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    for _ in 0..2 {
        assert!(no_new_material(&cfg, db).is_err());
        assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), head);
        assert!(kv(db, "archive:last_id").unwrap().is_none());
    }
    atomic(&path, &bytes).unwrap();
    git(&repo, &["add", "--", &path.to_string_lossy()], true).unwrap();
    assert_eq!(no_new_material(&cfg, db).unwrap()["committed"], true);
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
}

#[test]
fn fs_infra_054_unrelated_successor_cannot_acknowledge_a_partial_batch() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    fail_commit(&repo, &cfg, db);
    // Only one generated file is committed, all other files are now untracked.
    git(
        &repo,
        &["commit", "--only", "-m", "partial", "--", "index.json"],
        true,
    )
    .unwrap();
    git(&repo, &["restore", "--staged", "--", "."], true).unwrap();
    assert!(no_new_material(&cfg, db).is_err());
    assert!(kv(db, "archive:last_id").unwrap().is_none());
    assert!(kv(db, "archive:pending_git").unwrap().is_some());
}

#[test]
fn fs_infra_055_legacy_delta_includes_late_orders_without_claiming_private_files() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    archive_once(&cfg, db).unwrap();
    db.execute("INSERT INTO questions(id,status,student,group_name,created_at,kind) VALUES(8,'SENT','F','G','2026-01-04','阅读'),(13,'HUMAN','A','B','2026-01-04','写作')",[]).unwrap();
    git(&repo, &["config", "commit.gpgSign", "true"], true).unwrap();
    git(
        &repo,
        &[
            "config",
            "gpg.program",
            repo.join("missing-signing-command").to_str().unwrap(),
        ],
        true,
    )
    .unwrap();
    assert!(archive_once(&cfg, db).unwrap_err().contains("commit"));
    git(&repo, &["config", "commit.gpgSign", "false"], true).unwrap();
    db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
        .unwrap();
    put(db, "archive:last_run", &json!({"at":now(),"count":0})).unwrap();
    write(&repo.join("痛点汇总.md"), "private notes").unwrap();
    git(&repo, &["add", "痛点汇总.md"], true).unwrap();
    let result = no_new_material(&cfg, db).unwrap();
    assert_eq!(result["count"], 2);
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(13)));
    let files = git(&repo, &["ls-tree", "-r", "--name-only", "-z", "HEAD"], true).unwrap();
    assert!(files.contains("q8-阅读.md") && files.contains("q13-写作.json"));
    assert!(!files.contains("痛点汇总.md"));
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only", "-z"], true).unwrap(),
        "痛点汇总.md\0"
    );
    assert_eq!(no_new_material(&cfg, db).unwrap()["count"], 0);
}

#[test]
fn fs_infra_056_replay_resumes_between_atomic_file_replacements() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    let mut output = publish::Outputs::new(&repo).unwrap();
    for name in ["seed.txt", "second.md", "third.md"] {
        write(&output.target(&repo.join(name)).unwrap(), name).unwrap();
    }
    output.save(db, &cfg, &[11]).unwrap();
    let saved = kv(db, "archive:pending_git").unwrap().unwrap();
    let old = repo.join("second.md");
    let source = old.with_file_name(saved["files"]["second.md"]["temp"].as_str().unwrap());
    fs::rename(source, old).unwrap();
    let mut after = 0;
    assert_eq!(publish::finish(&repo, db, &mut after).unwrap(), (1, true));
    assert_eq!(after, 11);
    for name in ["seed.txt", "second.md", "third.md"] {
        assert_eq!(fs::read_to_string(repo.join(name)).unwrap(), name);
    }
    assert_eq!(publish::finish(&repo, db, &mut after).unwrap(), (0, false));
    assert!(
        git(&repo, &["status", "--porcelain"], true)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn fs_infra_057_merged_pages_use_the_staged_sidecar_and_keep_all_occurrences() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute(
        "UPDATE messages SET text='synthetic question about a particular relative clause'",
        [],
    )
    .unwrap();
    for n in [12, 13] {
        db.execute("INSERT INTO questions(id,status,student,group_name,created_at,kind) VALUES(?,'SENT','F','G','2026-01-04','阅读')",[n]).unwrap();
        db.execute("INSERT INTO messages(group_name,role,question_id,kind,text) VALUES('G','student',?,'text','synthetic question about a particular relative clause')",[n]).unwrap();
    }
    let result = run_with_model(&cfg, db, false, &mut |purpose, _, _, _| {
        if purpose == "archive_pain_summary" {
            Ok(json!({"groups":[{"ids":[11,12,13],"pain":"synthetic"}]}))
        } else {
            Err("offline".into())
        }
    })
    .unwrap();
    assert_eq!(result["count"], 3);
    assert_eq!(list(&read(&repo.join("index.json")), "items").len(), 1);
    let page = read(&repo.join("2026-01-02/合成群/q11-阅读.json"));
    assert_eq!(
        list(&page, "occurrences")
            .iter()
            .map(id)
            .collect::<Vec<_>>(),
        [11, 12, 13]
    );
    assert!(
        fs::read_to_string(repo.join("痛点汇总.md"))
            .unwrap()
            .contains("#13")
    );
    assert_eq!(no_new_material(&cfg, db).unwrap()["count"], 0);
}

#[test]
fn fs_infra_085_the_pain_summary_is_regrouped_weekly_not_on_every_archive() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    let mut next = 12;
    // Each run archives one new ticket; returns how often the summary was asked for.
    let mut archive = |manual: bool, reply: Option<Vec<i64>>| {
        let mut asked = 0;
        db.execute("INSERT INTO questions(id,status,student,group_name,created_at,kind) VALUES(?,'SENT','F','G','2026-01-04','阅读')",[next]).unwrap();
        db.execute("INSERT INTO messages(group_name,role,question_id,kind,text) VALUES('G','student',?1,'text','synthetic question '||?1)",[next]).unwrap();
        next += 1;
        run_with_model(&cfg, db, manual, &mut |purpose, _, _, _| {
            if purpose != "archive_pain_summary" {
                return Err("offline".into());
            }
            asked += 1;
            match &reply {
                Some(ids) => Ok(json!({"groups":[{"ids":ids,"pain":"synthetic"}]})),
                None => Err("offline".into()),
            }
        })
        .unwrap();
        asked
    };
    let summary = || fs::read_to_string(repo.join("痛点汇总.md")).unwrap();
    let age = |days: i64| {
        put(db, "archive:summary_at", &json!(Utc::now().timestamp() - days * 24 * 3600)).unwrap()
    };
    assert_eq!(archive(false, Some(vec![11, 12])), 1);
    assert!(summary().contains("#12"));
    assert_eq!(archive(false, Some(vec![11, 12, 13])), 0);
    assert!(!summary().contains("#13"), "new tickets wait for the weekly summary");
    assert!(read(&repo.join("index.json")).to_string().contains("q13"), "the page itself is archived");
    age(6);
    assert_eq!(archive(false, None), 0);
    age(7);
    // A failed grouping leaves the old summary and is tried again on the next run.
    assert_eq!(archive(false, None), 1);
    assert_eq!(archive(false, Some(vec![11, 12, 13, 14, 15, 16])), 1);
    assert!(summary().contains("#16"));
    assert_eq!(archive(true, Some((11..=17).collect())), 1, "the button always refreshes");
    assert!(summary().contains("#17"));
}

#[test]
fn fs_infra_058_archive_without_head_recovers_after_an_unrelated_followup() {
    let (home, mut cfg, store, _repo) = sample_archive();
    let repo = home.path().join("new-repo");
    ensure(&repo, "").unwrap();
    cfg.values["archive_repo_dir"] = json!(repo);
    git(
        &repo,
        &[
            "config",
            "core.hooksPath",
            home.path().join("hooks").to_str().unwrap(),
        ],
        true,
    )
    .unwrap();
    git(&repo, &["config", "commit.gpgSign", "false"], true).unwrap();
    let db = store.connection();
    db.execute_batch("CREATE TRIGGER fail_cursor BEFORE INSERT ON kv WHEN NEW.key='archive:last_id' BEGIN SELECT RAISE(ABORT,'synthetic rollback'); END;").unwrap();
    assert!(
        archive_once(&cfg, db)
            .unwrap_err()
            .contains("synthetic rollback")
    );
    db.execute_batch("DROP TRIGGER fail_cursor").unwrap();
    git(&repo, &["commit", "--allow-empty", "-m", "followup"], true).unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    no_new_material(&cfg, db).unwrap();
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), head);
}

#[test]
fn fs_infra_059_recovery_respects_privacy_and_destination_changes() {
    let (home, mut cfg, store, repo) = sample_archive();
    let db = store.connection();
    cfg.values["archive_anonymize"] = json!(false);
    cfg.values["archive_include_images"] = json!(true);
    fail_commit(&repo, &cfg, db);
    let saved = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    cfg.values["archive_anonymize"] = json!(true);
    cfg.values["archive_include_images"] = json!(false);
    assert!(no_new_material(&cfg, db).is_err());
    cfg.values["archive_anonymize"] = json!(false);
    cfg.values["archive_include_images"] = json!(true);
    cfg.values["archive_remote"] = json!(home.path().join("another.git"));
    assert!(no_new_material(&cfg, db).is_err());
    assert!(git(&repo, &["remote"], true).unwrap().is_empty());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), saved);
    assert!(kv(db, "archive:last_id").unwrap().is_none());
}

#[test]
fn fs_infra_060_recovery_pushes_only_the_verified_commit() {
    let (home, mut cfg, store, repo) = sample_archive();
    let db = store.connection();
    let bare = home.path().join("local.git");
    fs::create_dir(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"], true).unwrap();
    git(
        &bare,
        &[
            "config",
            "core.hooksPath",
            home.path().join("hooks").to_str().unwrap(),
        ],
        true,
    )
    .unwrap();
    cfg.values["archive_remote"] = json!(bare);
    cfg.values["archive_push"] = json!(true);
    ensure(&repo, bare.to_str().unwrap()).unwrap();
    git(&repo, &["push", "-u", "origin", "HEAD"], true).unwrap();
    db.execute_batch("CREATE TRIGGER fail_cursor BEFORE INSERT ON kv WHEN NEW.key='archive:last_id' BEGIN SELECT RAISE(ABORT,'synthetic rollback'); END;").unwrap();
    assert!(
        archive_once(&cfg, db)
            .unwrap_err()
            .contains("synthetic rollback")
    );
    db.execute_batch("DROP TRIGGER fail_cursor").unwrap();
    let expected = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    write(&repo.join("notes.txt"), "private changes").unwrap();
    git(&repo, &["add", "notes.txt"], true).unwrap();
    git(&repo, &["commit", "-m", "notes"], true).unwrap();
    let private = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    assert_eq!(no_new_material(&cfg, db).unwrap()["pushed"], true);
    for _ in 0..2 {
        assert_eq!(git(&bare, &["rev-parse", "HEAD"], true).unwrap(), expected);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), private);
        let _ = no_new_material(&cfg, db);
    }
    assert_eq!(git(&bare, &["rev-parse", "HEAD"], true).unwrap(), expected);
}

#[test]
fn fs_infra_061_unknown_legacy_fields_are_not_adopted() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    fail_commit(&repo, &cfg, db);
    db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
        .unwrap();
    let path = repo.join("2026-01-02/合成群/q11-阅读.json");
    let old = read(&path);
    for pointer in ["", "/occurrences/0", "/occurrences/0/pain", "/merged/0"] {
        let mut edited = old.clone();
        edited.pointer_mut(pointer).unwrap()["private_note"] = json!("private");
        write_json(&path, &edited).unwrap();
        git(&repo, &["add", "--", path.to_str().unwrap()], true).unwrap();
        assert!(no_new_material(&cfg, db).is_err(), "{pointer}");
        assert!(kv(db, "archive:last_id").unwrap().is_none());
    }
}

#[test]
fn fs_infra_062_edits_during_generation_do_not_become_archive_input() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    let dest = repo.join("2026-01-02/合成群/q11-阅读.md");
    let result = run_with_model(&cfg, db, false, &mut |purpose, _, _, _| {
        if purpose == "pain_points" {
            write(&dest, "manual edit").unwrap();
        }
        Err("fixture".into())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(dest).unwrap(), "manual edit");
    assert!(kv(db, "archive:pending_git").unwrap().is_none());
    assert!(kv(db, "archive:last_id").unwrap().is_none());
}

#[test]
fn fs_infra_063_edited_summary_does_not_block_new_pages() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    let path = repo.join("痛点汇总.md");
    write(&path, "manual notes").unwrap();
    git(&repo, &["add", "痛点汇总.md"], true).unwrap();
    let result = run_with_model(&cfg, db, false, &mut |purpose, _, _, _| {
        if purpose == "archive_pain_summary" {
            return Ok(json!({"groups":[{"ids":[11],"pain":"fixture"}]}));
        }
        Err("fixture".into())
    })
    .unwrap();
    assert_eq!(result["committed"], true);
    assert_eq!(result["summary_preserved"], true);
    assert_eq!(fs::read_to_string(path).unwrap(), "manual notes");
    assert!(
        !git(&repo, &["ls-tree", "--name-only", "-z", "HEAD"], true)
            .unwrap()
            .contains("痛点汇总.md")
    );
}

#[test]
fn fs_infra_064_anonymized_archives_do_not_publish_display_mentions() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute("UPDATE messages SET text='＠合成乙老师 请讲第7题'", [])
        .unwrap();
    db.execute(
        "UPDATE questions SET plan=?",
        [r#"[{"focus":"@合成乙老师 请讲第7题"}]"#],
    )
    .unwrap();
    let result = archive_once(&cfg, db).unwrap();
    assert_eq!(result["count"], 1);
    for relative in [
        "2026-01-02/合成群/q11-阅读.md",
        "2026-01-02/合成群/q11-阅读.json",
        "pain-points.csv",
        "index.json",
        "2026-01-02/README.md",
    ] {
        let t = fs::read_to_string(repo.join(relative)).unwrap();
        assert!(!t.contains("合成乙"), "{relative}");
        assert!(!t.contains("合成甲"));
        assert!(t.contains("第7题"));
    }
}

#[test]
fn fs_infra_065_legacy_resume_scrubs_the_whole_page_and_does_not_process_new_orders() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    db.execute("UPDATE messages SET text='＠合成乙老师 请讲第7题'", [])
        .unwrap();
    fail_commit(&repo, &cfg, db);
    db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
        .unwrap();
    let name = "2026-01-02/合成群/q11-阅读.md";
    let path = repo.join(name);
    let mut side = read(&path.with_extension("json"));
    let source = collect(db, 0, None, 1).unwrap().pop().unwrap();
    side["entry"]["asked"] = source["asked"].clone();
    side["occurrences"][0]["asked"] = source["asked"].clone();
    let first = &side["occurrences"][0];
    write_json(&path.with_extension("json"), &side).unwrap();
    write(
        &path,
        &render::question(&side["entry"], &first["pain"], s(first, "who"), &[], &side),
    )
    .unwrap();
    let mut index = read(&repo.join("index.json"));
    index["items"][0]["key"] = json!(material::problem_key(&source));
    write_json(&repo.join("index.json"), &index).unwrap();
    let summary = render::summary(
        &[json!({"ids":[11],"count":1,"pain":"合成语法"})],
        &BTreeMap::from([(11, name.to_owned())]),
        1,
    );
    write(&repo.join("痛点汇总.md"), &summary).unwrap();
    git(
        &repo,
        &["add", "2026-01-02", "index.json", "痛点汇总.md"],
        true,
    )
    .unwrap();
    db.execute(
        "INSERT INTO questions(id,status,student,group_name,created_at,kind)
        VALUES(12,'SENT','乙','合成群','2026-01-03','作文')",
        [],
    )
    .unwrap();
    let result = run_with_model(&cfg, db, true, &mut |_, _, _, _| {
        panic!("manual retry must not ask a model")
    })
    .unwrap();
    assert_eq!(result["count"], 1);
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
    assert!(
        git(&repo, &["status", "--porcelain"], true)
            .unwrap()
            .is_empty()
    );
    for file in [name, "2026-01-02/合成群/q11-阅读.json", "index.json"] {
        let text = git(&repo, &["show", &format!("HEAD:{file}")], true).unwrap();
        assert!(!text.contains("合成乙"));
        assert!(text.contains("第7题"));
    }
    assert!(
        git(&repo, &["show", "HEAD:痛点汇总.md"], true)
            .unwrap()
            .contains("合成语法")
    );
    assert_eq!(archive_once(&cfg, db).unwrap()["count"], 1);
}

#[test]
fn fs_infra_068_unverified_local_history_is_not_folded_into_a_first_push() {
    let (home, mut cfg, store, repo) = sample_archive();
    let remote = home.path().join("local.git");
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], true).unwrap();
    cfg.values["archive_remote"] = json!(remote);
    cfg.values["archive_push"] = json!(true);
    let db = store.connection();
    assert!(archive_once(&cfg, db).is_err());
    assert!(
        git(&remote, &["rev-parse", "--verify", "HEAD"], false)
            .unwrap()
            .is_empty()
    );
    assert!(kv(db, "archive:last_id").unwrap().is_none());
    assert!(!repo.join("index.json").exists());
}

#[test]
fn fs_infra_070_manual_sync_retries_the_sanitized_tip_before_any_new_orders() {
    let (home, mut cfg, store, repo) = sample_archive();
    let db = store.connection();
    let remote = home.path().join("first.git");
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], true).unwrap();
    cfg.values["archive_remote"] = json!(remote);
    cfg.values["archive_push"] = json!(true);
    ensure(&repo, remote.to_str().unwrap()).unwrap();
    git(&repo, &["push", "-u", "origin", "HEAD"], true).unwrap();
    let moved = home.path().join("not-available.git");
    fs::rename(&remote, &moved).unwrap();
    let first = process(
        &cfg,
        db,
        &repo,
        false,
        &mut |_, _, _, _| Err("offline".into()),
        || {},
    )
    .unwrap();
    assert_eq!(first["committed"], true);
    assert_eq!(first["pushed"], false);
    assert!(publish::awaiting_sync(db).unwrap());
    let audited = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    db.execute(
        "INSERT INTO questions(id,status,student,group_name,created_at,kind)
        VALUES(12,'SENT','乙','合成群','2026-01-03','作文')",
        [],
    )
    .unwrap();
    // Even with the old tracking reference, the new empty remote must
    // not receive the local branch's history.
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], true).unwrap();
    let retry = || {
        process(
            &cfg,
            db,
            &repo,
            true,
            &mut |_, _, _, _| panic!("must not collect new work"),
            || {},
        )
        .unwrap()
    };
    assert_eq!(retry()["pushed"], false);
    assert!(
        git(&remote, &["rev-parse", "--verify", "HEAD"], false)
            .unwrap()
            .is_empty()
    );
    fs::rename(&remote, home.path().join("second.git")).unwrap();
    fs::rename(&moved, &remote).unwrap();
    let done = retry();
    assert_eq!(done["pushed"], true);
    assert_eq!(done["count"], 0);
    assert_eq!(git(&remote, &["rev-parse", "HEAD"], true).unwrap(), audited);
    assert_eq!(kv(db, "archive:last_id").unwrap(), Some(json!(11)));
    assert!(!publish::awaiting_sync(db).unwrap());
}

#[test]
fn fs_infra_071_legacy_rejects_a_second_occurrence_of_a_valid_order() {
    let (_home, cfg, store, repo) = sample_archive();
    let db = store.connection();
    fail_commit(&repo, &cfg, db);
    db.execute("DELETE FROM kv WHERE key='archive:pending_git'", [])
        .unwrap();
    let name = "2026-01-02/合成群/q11-阅读.md";
    let path = repo.join(name);
    let mut side = read(&path.with_extension("json"));
    let mut copy = side["occurrences"][0].clone();
    copy["asked"] = json!(["private note"]);
    side["occurrences"].as_array_mut().unwrap().push(copy);
    let first = &side["occurrences"][0];
    write_json(&path.with_extension("json"), &side).unwrap();
    write(
        &path,
        &render::question(&side["entry"], &first["pain"], s(first, "who"), &[], &side),
    )
    .unwrap();
    let mut index = read(&repo.join("index.json"));
    index["items"][0]["count"] = json!(2);
    write_json(&repo.join("index.json"), &index).unwrap();
    git(&repo, &["add", "2026-01-02", "index.json"], true).unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    assert!(no_new_material(&cfg, db).is_err());
    assert!(kv(db, "archive:last_id").unwrap().is_none());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"], true).unwrap(), head);
}

#[test]
fn fs_infra_072_hidden_names_are_removed_from_raw_and_derived_fields() {
    let (_home, mut cfg, store, _repo) = sample_archive();
    cfg.values["staff_names"] = json!(["老师", "合成乙老师"]);
    let names = known_names(store.connection(), &cfg).unwrap();
    let mut entry = json!({"asked":["请老师讲解题面"],"original":"合成甲的问题","problem_text":"合成乙老师的讲义","original_source":"文档 合成甲","wrong":[{"text":"＠合成乙老师 申请"}],"answer":"合成甲 的问题","plan":[{"focus":"合成甲"}]});
    anonymize_content(&mut entry, names.as_ref());
    let old = entry.clone();
    anonymize_content(&mut entry, names.as_ref());
    assert_eq!(old, entry);
    assert_eq!(entry["asked"][0], "请老师讲解题面");
    for name in ["合成甲", "合成乙"] {
        assert!(!entry.to_string().contains(name));
    }
    let mut contact = json!("contact_test@example.invalid");
    redact(&mut contact, names.as_ref());
    assert_eq!(contact, "某人");
}

#[test]
fn fs_infra_021_archive_retries_pending_pushes() {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("archive");
    let remote = home.path().join("origin.git");
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], true).unwrap();
    ensure(&repo, remote.to_str().unwrap()).unwrap();
    let hooks = home.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    for path in [&repo, &remote] {
        git(
            path,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
            true,
        )
        .unwrap();
    }
    git(&repo, &["config", "user.name", "Archive Test"], true).unwrap();
    git(
        &repo,
        &["config", "user.email", "archive@example.invalid"],
        true,
    )
    .unwrap();
    git(&repo, &["config", "commit.gpgSign", "false"], true).unwrap();
    write_json(&repo.join("index.json"), &json!({"items":[]})).unwrap();
    git(&repo, &["add", "index.json"], true).unwrap();
    git(&repo, &["commit", "-m", "Initial archive"], true).unwrap();

    let mut cfg = Settings::load(home.path());
    cfg.values["archive_remote"] = json!(remote);
    cfg.values["archive_push"] = json!(true);
    let store = Store::open(&home.path().join("fixture.db")).unwrap();
    let db = store.connection();
    let run = |retry_wait: &mut dyn FnMut()| {
        let result = process(
            &cfg,
            db,
            &repo,
            false,
            &mut |_, _, _, _| {
                panic!("empty archive must not call the model");
            },
            retry_wait,
        )
        .unwrap();
        assert_eq!(result["count"], 0);
        assert_eq!(result["committed"], false);
        assert_eq!(kv(db, "archive:last_run").unwrap(), Some(result.clone()));
        result
    };
    let commit = || git(&repo, &["commit", "--allow-empty", "-m", "Backlog"], true).unwrap();
    let head = || git(&repo, &["rev-parse", "HEAD"], true).unwrap();
    let remote_head = || git(&remote, &["rev-parse", "HEAD"], true).unwrap();
    let set_push_url = |path: &Path| {
        git(
            &repo,
            &["config", "remote.origin.pushurl", path.to_str().unwrap()],
            true,
        )
        .unwrap();
    };

    // A branch without an upstream needs an initial push, even with no new questions.
    let result = run(&mut || {});
    assert_eq!(result["pushed"], true, "{result}");
    assert!(result.get("error").is_none());
    assert_eq!(head(), remote_head());

    // A previously committed archive is pushed by an empty automatic sweep.
    commit();
    assert_ne!(head(), remote_head());
    let result = run(&mut || panic!("unexpected retry"));
    assert_eq!(result["pushed"], true);
    assert!(result.get("error").is_none());
    assert_eq!(head(), remote_head());

    // An invalid local push URL would fail if an up-to-date branch were pushed.
    let missing = home.path().join("missing-origin.git");
    set_push_url(&missing);
    let result = run(&mut || panic!("up-to-date branch must not push"));
    assert_eq!(result["pushed"], false);
    assert!(result.get("error").is_none());

    // Repair the local push URL during the retry wait to simulate a transient failure.
    commit();
    let mut retried = false;
    let result = run(&mut || {
        retried = true;
        set_push_url(&remote);
    });
    assert!(retried);
    assert_eq!(result["pushed"], true);
    assert!(result.get("error").is_none());
    assert_eq!(head(), remote_head());

    // Both destinations are missing, so the second failure is returned and saved.
    commit();
    set_push_url(&missing);
    let result = run(&mut || set_push_url(&home.path().join("missing-second.git")));
    assert_eq!(result["pushed"], false);
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("missing-second.git")
    );
    assert_ne!(head(), remote_head());
}
