use super::*;
use crate::store::Store;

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
