//! Cursor failure evidence. Only files proven to belong to a recorder-generated manifest may be retired.
use super::{ledger, state::PARSER_VERSION};
use chrono::Local;
use regex::Regex;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime},
};
use tempfile::tempfile_in;

const LIMIT: u64 = 256 * 1024 * 1024;
static WRITERS: Mutex<()> = Mutex::new(());
static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\\/:*?"<>|]+"#).unwrap());
static FOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{8}-\d{6}-\d{6}-.+-[a-z_]+$").unwrap());
static FRAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{2,}\.png$").unwrap());

fn linked(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    m.file_type().is_symlink()
}
fn real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !linked(&m))
}
fn real_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !linked(&m))
}
fn safe_group(g: &str) -> String {
    FORBIDDEN.replace_all(g, "_").into_owned()
}

/// Claim at most three captures per rolling hour for each group, across service restarts.
pub fn claim_shadow_report(db: &mut Connection, g: &str, now: f64) -> rusqlite::Result<bool> {
    claim_report(db, format!("cursor_shadow_reports:{g}"), now)
}

#[cfg(all(windows, feature = "native-ocr"))]
pub(super) fn claim_unconfirmed_report(db: &mut Connection, g: &str, now: f64) -> bool {
    claim_report(db, format!("cursor_unconfirmed_reports:{g}"), now).unwrap_or(false)
}

#[cfg(all(windows, feature = "native-ocr"))]
pub(super) fn claim_gap_report(db: &mut Connection, g: &str, now: f64) -> bool {
    claim_report(db, format!("cursor_gap_reports:{g}"), now).unwrap_or(false)
}

fn claim_report(db: &mut Connection, key: String, now: f64) -> rusqlite::Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut recent = ledger::kv(&tx, &key)?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    recent.retain(|v| v.as_f64().is_some_and(|t| t > now - 3600.));
    if recent.len() >= 3 {
        tx.commit()?;
        return Ok(false);
    }
    recent.push(json!(now));
    ledger::put(&tx, &key, &json!(recent))?;
    tx.commit()?;
    Ok(true)
}
pub struct CaseRecorder {
    pub root: PathBuf,
    keep: Duration,
    limit: u64,
    buffer: File,
    end: u64,
    ranges: Vec<Option<(u64, u64)>>,
}
impl CaseRecorder {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        Self::with_limits(data_dir, 14, LIMIT)
    }
    pub fn with_limits(data: &Path, days: u64, limit: u64) -> io::Result<Self> {
        let primary = data.join("cursor-cases");
        let root = if fs::symlink_metadata(&primary).is_ok_and(|m| linked(&m)) {
            data.join("cursor-cases-local")
        } else {
            primary
        };
        Ok(Self {
            root,
            keep: Duration::from_secs(days.saturating_mul(86400)),
            limit,
            buffer: tempfile_in(data)?,
            end: 0,
            ranges: vec![],
        })
    }
    pub fn remember_page(&mut self, png: Option<&[u8]>) -> io::Result<()> {
        self.ranges.push(None);
        if let Some(png) = png {
            let size = png.len() as u64;
            if self.end.saturating_add(size) <= self.limit {
                self.buffer.seek(SeekFrom::Start(self.end))?;
                self.buffer.write_all(png)?;
                *self.ranges.last_mut().unwrap() = Some((self.end, size));
                self.end += size;
            }
        }
        Ok(())
    }
    #[cfg(all(windows, feature = "native-ocr"))]
    pub(super) fn page_count(&self) -> usize {
        self.ranges.len()
    }
    pub fn page_bytes(&mut self, index: usize) -> io::Result<Option<Vec<u8>>> {
        let Some((offset, size)) = self.ranges.get(index).copied().flatten() else {
            return Ok(None);
        };
        self.buffer.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; size as usize];
        self.buffer.read_exact(&mut bytes)?;
        Ok(Some(bytes))
    }
    pub fn load(folder: &Path) -> io::Result<Value> {
        Ok(serde_json::from_reader(File::open(
            folder.join("case.json"),
        )?)?)
    }
    fn safe_root(&self) -> io::Result<bool> {
        if self.root.ancestors().skip(1).any(|p| !real_dir(p)) {
            return Ok(false);
        }
        match fs::create_dir(&self.root) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        Ok(real_dir(&self.root))
    }
    fn owned(&self, dir: &Path) -> Option<Vec<PathBuf>> {
        let name = dir.file_name()?.to_str()?;
        if !FOLDER.is_match(name) || !real_dir(dir) {
            return None;
        }
        let frames = dir.join("frames");
        let mut manifest = dir.join("case.json");
        if !manifest.exists() {
            manifest = dir.join("case.tmp")
        }
        let contents = fs::read_dir(dir)
            .ok()?
            .map(|v| v.map(|e| e.path()))
            .collect::<io::Result<BTreeSet<_>>>()
            .ok()?;
        if contents != BTreeSet::from([frames.clone(), manifest.clone()])
            || !real_dir(&frames)
            || !real_file(&manifest)
        {
            return None;
        }
        let case: Value = serde_json::from_reader(File::open(&manifest).ok()?).ok()?;
        if case.get("parser_version").is_none()
            || name.get(23..)?
                != format!(
                    "{}-{}",
                    safe_group(case["group"].as_str()?),
                    case["kind"].as_str()?
                )
        {
            return None;
        }
        let inventory = case.get("frame_files").filter(|v| !v.is_null());
        let n = case["pages"].as_array().map_or(1, |v| v.len().max(1));
        let mut files = vec![];
        for e in fs::read_dir(&frames).ok()? {
            let p = e.ok()?.path();
            let f = p.file_name()?.to_str()?;
            if !FRAME.is_match(f) || !real_file(&p) {
                return None;
            }
            if let Some(inventory) = inventory {
                if inventory[f].as_u64()? != fs::metadata(&p).ok()?.len() {
                    return None;
                }
            } else if p.file_stem()?.to_str()?.parse::<usize>().ok()? >= n {
                return None;
            }
            files.push(p);
        }
        files.push(manifest);
        Some(files)
    }
    pub fn prune(&mut self, reserve: u64) -> io::Result<bool> {
        let _guard = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(reserve)
    }
    fn prune_locked(&self, reserve: u64) -> io::Result<bool> {
        if reserve > self.limit || !self.safe_root()? {
            return Ok(false);
        }
        let mut total = 0u64;
        let mut pending = vec![self.root.clone()];
        while let Some(dir) = pending.pop() {
            for e in fs::read_dir(dir)? {
                let path = e?.path();
                let m = fs::symlink_metadata(&path)?;
                if linked(&m) {
                    continue;
                }
                if m.is_dir() {
                    pending.push(path)
                } else {
                    total = total.saturating_add(m.len());
                }
            }
        }
        let now = SystemTime::now();
        let mut dirs = fs::read_dir(&self.root)?
            .map(|e| e.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()?;
        dirs.sort();
        for d in dirs {
            let m = fs::symlink_metadata(&d)?;
            if linked(&m) {
                continue;
            }
            let expired = m
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > self.keep);
            if total.saturating_add(reserve) <= self.limit && !expired {
                continue;
            }
            let Some(files) = self.owned(&d) else {
                continue;
            };
            for path in files {
                let size = fs::symlink_metadata(&path)?.len();
                fs::remove_file(path)?;
                total = total.saturating_sub(size);
            }
            fs::remove_dir(d.join("frames"))?;
            fs::remove_dir(d)?;
        }
        Ok(total.saturating_add(reserve) <= self.limit)
    }
    /// Inputs are the Python manifest fields. Internal identity, inventory and retention limits are generated here.
    pub fn record(
        &mut self,
        group: &str,
        kind: &str,
        detail: &Value,
    ) -> io::Result<Option<PathBuf>> {
        if kind.is_empty() || !kind.bytes().all(|c| c.is_ascii_lowercase() || c == b'_') {
            return Ok(None);
        }
        let now = Local::now();
        let name = format!(
            "{}-{}-{}",
            now.format("%Y%m%d-%H%M%S-%6f"),
            safe_group(group),
            kind
        );
        let folder = self.root.join(name);
        if folder.parent() != Some(self.root.as_path()) {
            return Ok(None);
        }
        let mut info = json!({"group":group,"kind":kind,"at":now.to_rfc3339_opts(chrono::SecondsFormat::Secs,false),"note":"","parser_version":PARSER_VERSION,
            "view":[],"pages":[],"tail":[],"saved":null,"state":null,"ledger":[],"decision":null,"expected":null,"frame_files":{}});
        for k in [
            "note", "view", "pages", "tail", "saved", "state", "ledger", "decision",
        ] {
            if let Some(v) = detail.get(k) {
                info[k] = v.clone();
            }
        }
        if let Some(t) = info["tail"].as_array_mut() {
            t.truncate(200);
        }
        if let Some(l) = info["ledger"].as_array_mut() {
            l.drain(..l.len().saturating_sub(60));
        }
        // A gap report describes just the two adjacent screens that failed to join.
        let frames_to_save = match kind {
            "unconfirmed" => &self.ranges[..self.ranges.len().min(1)],
            "unread_gap" => &self.ranges[self.ranges.len().saturating_sub(2)..],
            _ => &self.ranges[..],
        };
        for (i, r) in frames_to_save.iter().enumerate() {
            if let Some((_, size)) = r {
                info["frame_files"][format!("{i:02}.png")] = json!(size);
            }
        }
        let manifest = serde_json::to_vec_pretty(&info)?;
        let _guard = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let bytes: u64 = frames_to_save.iter().flatten().map(|(_, size)| size).sum();
        if !self.prune_locked(bytes.saturating_add(manifest.len() as u64))? {
            return Ok(None);
        }
        fs::create_dir(&folder)?;
        let frames = folder.join("frames");
        fs::create_dir(&frames)?;
        let temp = folder.join("case.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&manifest)?;
        drop(file);
        for (i, range) in frames_to_save.iter().enumerate() {
            if let Some((start, size)) = range {
                self.buffer.seek(SeekFrom::Start(*start))?;
                let target = frames.join(format!("{i:02}.png"));
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(target)?;
                if io::copy(&mut (&mut self.buffer).take(*size), &mut f)? != *size {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "cursor frame buffer",
                    ));
                }
            }
        }
        fs::rename(&temp, folder.join("case.json"))?;
        Ok(Some(folder))
    }
}
