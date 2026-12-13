//! Scope archive commits to generated files. A failed commit leaves durable
//! evidence, independent of the already-written page index and CSV.
use super::*;
use sha2::Sha256;

const PENDING: &str = "archive:pending_git";
const CONFLICT: &str = "归档目标有其他修改，已保留文件与上次进度，请核对后重试";

fn names(repo: &Path, args: &[&str]) -> Result<BTreeSet<String>, String> {
    Ok(git(repo, args, true)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}
fn staged(repo: &Path) -> Result<BTreeSet<String>, String> {
    names(
        repo,
        &["diff", "--cached", "--name-only", "--no-renames", "-z"],
    )
}
fn changed(repo: &Path) -> Result<BTreeSet<String>, String> {
    names(repo, &["diff", "--name-only", "--no-renames", "-z"])
}
fn head(repo: &Path) -> Result<String, String> {
    git(repo, &["rev-parse", "--verify", "HEAD"], false)
}

const TIP: &str = "archive:verified_tip";
const POLICY_CONFLICT: &str = "待归档批次的脱敏选项或目标仓库已变化，已保留现场";
fn policy(cfg: &Settings) -> String {
    let identity = json!([
        cfg.values["archive_remote"].as_str().unwrap_or("").trim(),
        truthy(&cfg.values["archive_anonymize"]),
        truthy(&cfg.values["archive_include_images"])
    ]);
    format!("{:x}", Sha256::digest(identity.to_string()))
}
pub(super) fn validate_destination(
    cfg: &Settings,
    db: &Connection,
    repo: &Path,
) -> Result<(), String> {
    if let Some(pending) = kv(db, PENDING).map_err(err)? {
        if s(&pending, "policy") != policy(cfg)
            || pending["repo"] != json!(repo.canonicalize().map_err(err)?)
        {
            return Err(POLICY_CONFLICT.into());
        }
    }
    Ok(())
}
fn clean_inputs(repo: &Path) -> Result<BTreeSet<String>, String> {
    let mut changes = staged(repo)?;
    changes.extend(changed(repo)?);
    changes.extend(names(repo, &["ls-files", "--others", "-z"])?);
    Ok(changes)
}

// Before the journal exists, do not treat arbitrary local history as a
// generated archive. Empty installation metadata or empty backlog commits
// are the only unverified payloads eligible for an automatic retry.
fn checked_base(repo: &Path, current: &str) -> Result<(), String> {
    if current.is_empty() {
        return Ok(());
    }
    let branch = git(repo, &["branch", "--show-current"], true)?;
    if branch.is_empty() {
        return Err(POLICY_CONFLICT.into());
    }
    let tracked = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}"),
        ],
        false,
    )?;
    if current == tracked {
        return Ok(());
    }
    let range = if tracked.is_empty() {
        current.to_owned()
    } else {
        format!("{tracked}..{current}")
    };
    if git(repo, &["rev-list", "--merges", "--count", &range], true)? != "0" {
        return Err(POLICY_CONFLICT.into());
    }
    let files = git(
        repo,
        &[
            "log",
            "--format=",
            "--no-renames",
            "--name-only",
            "-z",
            &range,
        ],
        true,
    )?;
    if files.is_empty() {
        return Ok(());
    }
    if tracked.is_empty()
        && files == "index.json\0"
        && serde_json::from_str::<Value>(&git(
            repo,
            &["show", &format!("{current}:index.json")],
            true,
        )?)
        .ok()
            == Some(json!({"items":[]}))
    {
        return Ok(());
    }
    Err(POLICY_CONFLICT.into())
}

pub(super) fn can_extend(repo: &Path, db: &Connection, cfg: &Settings) -> Result<(), String> {
    let Some(tip) = kv(db, TIP).map_err(err)? else {
        if truthy(&cfg.values["archive_push"]) && truthy(&cfg.values["archive_remote"]) {
            checked_base(repo, &head(repo)?)?;
        }
        return Ok(());
    };
    if truthy(&cfg.values["archive_push"])
        && !cfg.values["archive_remote"]
            .as_str()
            .unwrap_or("")
            .is_empty()
        && (s(&tip, "sha") != head(repo)?
            || s(&tip, "policy") != policy(cfg)
            || tip["repo"] != json!(repo.canonicalize().map_err(err)?))
    {
        return Err(POLICY_CONFLICT.into());
    }
    Ok(())
}

// After a crash a newer local commit can already exist. Pin the outgoing
// refspec to the verified archive object, including on the second attempt.
pub(super) fn push_target(
    repo: &Path,
    db: &Connection,
    cfg: &Settings,
    requested: bool,
) -> Result<Option<String>, String> {
    let Some(tip) = kv(db, TIP).map_err(err)? else {
        // Compare the configured remote explicitly. An exact object refspec
        // need not set a local branch's tracking reference.
        let sha = head(repo)?;
        if sha.is_empty() {
            return Ok(None);
        }
        let branch = git(repo, &["branch", "--show-current"], true)?;
        let upstream = git(
            repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/remotes/origin/{branch}"),
            ],
            false,
        )?;
        if !requested && sha == upstream {
            return Ok(None);
        }
        checked_base(repo, &sha)?;
        return Ok(Some(format!("{sha}:refs/heads/{branch}")));
    };
    let branch = git(repo, &["branch", "--show-current"], true)?;
    let sha = s(&tip, "sha");
    if branch.is_empty()
        || s(&tip, "branch") != branch
        || s(&tip, "policy") != policy(cfg)
        || tip["repo"] != json!(repo.canonicalize().map_err(err)?)
        || sha.len() < 40
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        || git(
            repo,
            &["remote", "get-url", "--push", "--all", "origin"],
            true,
        )? != cfg.values["archive_remote"].as_str().unwrap_or("").trim()
    {
        return Err(POLICY_CONFLICT.into());
    }
    let upstream = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}"),
        ],
        false,
    )?;
    if upstream == sha && !requested && tip["pending_push"] != true {
        return Ok(None);
    }
    Ok(Some(format!("{sha}:refs/heads/{branch}")))
}

pub(super) fn awaiting_sync(db: &Connection) -> Result<bool, String> {
    Ok(kv(db, TIP)
        .map_err(err)?
        .is_some_and(|tip| tip["pending_push"] == true))
}

/// Validate both possible Git destinations on *each* attempt. A stale
/// remote-tracking ref alone does not prove that this archive is already
/// present at the configured destination.
pub(super) fn sync(
    repo: &Path,
    db: &Connection,
    cfg: &Settings,
    target: &str,
) -> Result<(), String> {
    let remote = cfg.values["archive_remote"].as_str().unwrap_or("").trim();
    let push_urls = git(
        repo,
        &["remote", "get-url", "--push", "--all", "origin"],
        true,
    )?;
    if remote.is_empty()
        || git(repo, &["remote", "get-url", "--all", "origin"], true)? != remote
        || push_urls != remote
    {
        // Only local file destinations can be named in a diagnostic.
        let label = if Path::new(&push_urls).is_absolute() && !push_urls.contains(['\n', '\r']) {
            Path::new(&push_urls)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
        } else {
            ""
        };
        return Err(format!("{POLICY_CONFLICT} {label}").trim_end().to_owned());
    }
    let (sha, branch) = target.split_once(':').ok_or(POLICY_CONFLICT)?;
    let mut tip = kv(db, TIP).map_err(err)?;
    let base = if let Some(verified) = tip.as_ref() {
        if s(verified, "sha") != sha
            || s(verified, "policy") != policy(cfg)
            || format!("refs/heads/{}", s(verified, "branch")) != branch
        {
            return Err(POLICY_CONFLICT.into());
        }
        s(verified, "remote_base").to_owned()
    } else {
        let name = branch.strip_prefix("refs/heads/").ok_or(POLICY_CONFLICT)?;
        git(
            repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/remotes/origin/{name}"),
            ],
            false,
        )?
    };
    let remote_line = git(repo, &["ls-remote", "--refs", "origin", branch], true)?;
    let before = if remote_line.is_empty() {
        ""
    } else {
        let (oid, reference) = remote_line.split_once('\t').ok_or(POLICY_CONFLICT)?;
        if reference != branch {
            return Err(POLICY_CONFLICT.into());
        }
        oid
    };
    if before != sha {
        if before != base {
            return Err(POLICY_CONFLICT.into());
        }
        git(
            repo,
            &[
                "push",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "origin",
                target,
            ],
            true,
        )?;
    }
    if let Some(tip) = tip.as_mut() {
        tip["pending_push"] = false.into();
        tip["remote_base"] = sha.into();
        put(db, TIP, tip)?;
    }
    Ok(())
}

fn checked(repo: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = page(repo, relative)?;
    let canonical = repo.canonicalize().map_err(err)?;
    for p in path.ancestors().take_while(|p| *p != repo) {
        if p.is_symlink() {
            return Err(CONFLICT.into());
        }
        if p.try_exists().map_err(err)? && !p.canonicalize().map_err(err)?.starts_with(&canonical) {
            return Err(CONFLICT.into());
        }
    }
    Ok(path)
}

fn digest(path: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path).map_err(err)?, &mut hash).map_err(err)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn present(path: &Path) -> Result<Value, String> {
    if path.try_exists().map_err(err)? {
        Ok(json!(digest(path)?))
    } else {
        Ok(Value::Null)
    }
}

// Only scratch files change while computing the batch. Their names and hashes
// are durable before replacing even the first target. A subsequent run can
// distinguish a not-yet-installed file from a user edit.
pub(super) struct Outputs<'a> {
    repo: &'a Path,
    base: String,
    protected: BTreeSet<String>,
    prepared: BTreeMap<String, (Value, tempfile::TempPath)>,
}
impl<'a> Outputs<'a> {
    pub(super) fn new(repo: &'a Path) -> Result<Self, String> {
        let protected = clean_inputs(repo)?;
        Ok(Self {
            repo,
            base: head(repo)?,
            protected,
            prepared: BTreeMap::new(),
        })
    }
    pub(super) fn protected(&self, relative: &str) -> bool {
        self.protected.contains(relative)
    }
    fn relative(&self, path: &Path) -> Result<String, String> {
        Ok(path
            .strip_prefix(self.repo)
            .map_err(err)?
            .to_str()
            .ok_or(CONFLICT)?
            .replace('\\', "/"))
    }
    pub(super) fn target(&mut self, path: &Path) -> Result<PathBuf, String> {
        let name = self.relative(path)?;
        if self.protected.contains(&name) {
            return Err(CONFLICT.into());
        }
        if let Some((_, file)) = self.prepared.get(&name) {
            return Ok(file.to_path_buf());
        }
        let path = checked(self.repo, &name)?;
        let parent = path.parent().ok_or(CONFLICT)?;
        fs::create_dir_all(parent).map_err(err)?;
        let file = tempfile::Builder::new()
            .prefix(".aa-batch-")
            .tempfile_in(parent)
            .map_err(err)?
            .into_temp_path();
        let result = file.to_path_buf();
        self.prepared.insert(name, (present(&path)?, file));
        Ok(result)
    }
    pub(super) fn source(&self, path: &Path) -> Result<PathBuf, String> {
        let name = self.relative(path)?;
        Ok(self
            .prepared
            .get(&name)
            .map_or_else(|| path.to_owned(), |(_, tmp)| tmp.to_path_buf()))
    }
    pub(super) fn save(self, db: &Connection, cfg: &Settings, ids: &[i64]) -> Result<(), String> {
        if head(self.repo)? != self.base {
            return Err(CONFLICT.into());
        }
        let dirty = clean_inputs(self.repo)?;
        let mut files = BTreeMap::new();
        for (relative, (old, file)) in &self.prepared {
            if dirty.contains(relative) || present(&checked(self.repo, relative)?)? != *old {
                return Err(CONFLICT.into());
            }
            let temp = file.file_name().and_then(|s| s.to_str()).ok_or(CONFLICT)?;
            files.insert(
                relative.clone(),
                json!({"old":old,"temp":temp,"hash":digest(file)?}),
            );
        }
        record(self.repo, db, cfg, ids, &self.base, &files)?;
        for (_, file) in self.prepared.into_values() {
            file.keep().map_err(err)?;
        }
        Ok(())
    }
}
fn record(
    repo: &Path,
    db: &Connection,
    cfg: &Settings,
    ids: &[i64],
    base: &str,
    files: &BTreeMap<String, Value>,
) -> Result<(), String> {
    let canonical = repo.canonicalize().map_err(err)?;
    let branch = git(repo, &["branch", "--show-current"], true)?;
    let remote_base = if let Some(previous) = kv(db, TIP).map_err(err)? {
        s(&previous, "remote_base").to_owned()
    } else {
        git(
            repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/remotes/origin/{branch}"),
            ],
            false,
        )?
    };
    let pending_push = truthy(&cfg.values["archive_push"]) && truthy(&cfg.values["archive_remote"]);
    put(
        db,
        PENDING,
        &json!({"repo":canonical,"base":base,"policy":policy(cfg),"branch":branch,
            "remote_base":remote_base,"pending_push":pending_push,"files":files,"ids":ids}),
    )
}
fn install(repo: &Path, name: &str, expected: &Value, unchanged_head: bool) -> Result<(), String> {
    let path = checked(repo, name)?;
    let actual = present(&path)?;
    let hash = expected["hash"].as_str().ok_or(CONFLICT)?;
    if let Some(temp) = expected["temp"].as_str() {
        if !temp.starts_with(".aa-batch-") || temp.contains(['\\', '/']) {
            return Err(CONFLICT.into());
        }
        let source = path.with_file_name(temp);
        if source.try_exists().map_err(err)? {
            if !unchanged_head
                || source.is_symlink()
                || actual != expected["old"]
                || digest(&source)? != hash
            {
                return Err(CONFLICT.into());
            }
            fs::rename(&source, &path).map_err(err)?;
            return Ok(());
        }
    }
    if actual != hash {
        return Err(CONFLICT.into());
    }
    Ok(())
}

fn check_commit(repo: &Path, base: &str, paths: &BTreeSet<String>) -> Result<String, String> {
    // git diff omits untracked files. Check membership as well as content
    // so committing only an index page cannot advance a whole batch.
    let tree = names(repo, &["ls-tree", "-r", "-z", "--name-only", "HEAD"])?;
    if !paths.is_subset(&tree)
        || !staged(repo)?.is_disjoint(paths)
        || !changed(repo)?.is_disjoint(paths)
    {
        return Err(CONFLICT.into());
    }
    if head(repo)? == base {
        return Ok(base.to_owned());
    }
    let range = if base.is_empty() {
        "HEAD".to_owned()
    } else {
        format!("{base}..HEAD")
    };
    let history = git(
        repo,
        &["rev-list", "--first-parent", "--reverse", &range],
        true,
    )?;
    let commit = history.lines().next().ok_or(CONFLICT)?;
    let actual = names(
        repo,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-z",
            "-r",
            commit,
        ],
    )?;
    if actual.is_empty()
        || !actual.is_subset(paths)
        || git(repo, &["log", "-1", "--format=%P", commit], true)? != base
        || history.lines().nth(1).is_some()
            && !names(
                repo,
                &["diff", "--name-only", "--no-renames", "-z", commit, "HEAD"],
            )?
            .is_disjoint(paths)
    {
        return Err(CONFLICT.into());
    }
    Ok(commit.to_owned())
}
// Git reads a NUL-delimited literal file list. This works for bracketed
// group names and batches beyond the Windows command line length limit.
pub(super) fn finish(
    repo: &Path,
    db: &Connection,
    after: &mut i64,
) -> Result<(usize, bool), String> {
    let Some(batch) = kv(db, PENDING).map_err(err)? else {
        return Ok((0, false));
    };
    let canonical = repo.canonicalize().map_err(err)?;
    let ids = list(&batch, "ids");
    let first = ids.first().and_then(Value::as_i64).ok_or(CONFLICT)?;
    let last = ids.last().and_then(Value::as_i64).ok_or(CONFLICT)?;
    let files = batch["files"].as_object().ok_or(CONFLICT)?;
    if batch["repo"] != json!(canonical)
        || files.is_empty()
        || s(&batch, "branch") != git(repo, &["branch", "--show-current"], true)?
    {
        return Err(CONFLICT.into());
    }
    let mut list_file = NamedTempFile::new().map_err(err)?;
    let mut paths = BTreeSet::new();
    let base = s(&batch, "base");
    let unchanged_head = head(repo)? == base;
    for (name, expected) in files {
        install(repo, name, expected, unchanged_head)?;
        write!(list_file, ":(literal){name}\0").map_err(err)?;
        paths.insert(name.clone());
    }
    list_file.flush().map_err(err)?;
    let spec = format!(
        "--pathspec-from-file={}",
        list_file.path().to_str().ok_or(CONFLICT)?
    );
    let mut committed = false;
    if unchanged_head {
        // A staged file edited again after failure is no longer our snapshot.
        let cached = staged(repo)?;
        let modified = changed(repo)?;
        if !modified.is_disjoint(&cached) {
            let index = index_ids(repo)?;
            for p in modified
                .intersection(&cached)
                .filter(|p| paths.contains(*p))
            {
                // Recovery can deliberately scrub a staged pre-journal page.
                // Only the exact verified index entry may be replaced.
                let expected = &files[p];
                if expected["temp"].is_null()
                    || expected["index"].as_str().is_none()
                    || expected["index"].as_str() != index.get(p).map(String::as_str)
                    || present(&checked(repo, p)?)? != expected["hash"]
                {
                    return Err(CONFLICT.into());
                }
            }
        }
        git(repo, &["add", &spec, "--pathspec-file-nul"], true)?;
        if !staged(repo)?.is_disjoint(&paths) {
            let label = format!("答疑归档：{} 道题（#{first}–#{last}）", ids.len());
            git(
                repo,
                &[
                    "commit",
                    "--only",
                    "-m",
                    &label,
                    &spec,
                    "--pathspec-file-nul",
                ],
                true,
            )?;
            committed = true;
        }
    }
    let sha = check_commit(repo, base, &paths)?;
    for (name, expected) in files {
        if present(&checked(repo, name)?)? != expected["hash"] {
            return Err(CONFLICT.into());
        }
    }
    let next = (*after).max(ids.iter().filter_map(Value::as_i64).max().ok_or(CONFLICT)?);
    let tx = db.unchecked_transaction().map_err(err)?;
    put(&tx, "archive:last_id", &json!(next))?;
    put(
        &tx,
        TIP,
        &json!({"sha":sha,"repo":batch["repo"],"policy":batch["policy"],"branch":batch["branch"],
            "remote_base":batch["remote_base"],"pending_push":batch["pending_push"]}),
    )?;
    tx.execute("DELETE FROM kv WHERE key=?", [PENDING])
        .map_err(err)?;
    tx.commit().map_err(err)?;
    *after = next;
    Ok((ids.len(), committed))
}

fn index_ids(repo: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut result = BTreeMap::new();
    for line in git(repo, &["ls-files", "--stage", "-z"], true)?.split_terminator('\0') {
        let (info, path) = line.split_once('\t').ok_or(CONFLICT)?;
        if result.insert(path.to_owned(), info.to_owned()).is_some() {
            return Err(CONFLICT.into());
        }
    }
    Ok(result)
}

mod legacy;
pub(super) use legacy::resume as legacy;
