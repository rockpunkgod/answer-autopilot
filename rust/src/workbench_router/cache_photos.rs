//! Local workbench recovery. Client selections are content hashes, never cache paths.
use super::*;
use crate::cursor::ledger::{event_timestamp_value, kv};
use crate::intake::{StudentMessage, record_part};
use crate::store::rows;
use files::Window;
use image::{GenericImageView, ImageFormat};
use rusqlite::Transaction;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

mod files;
pub(super) const LIST: &str = "/api/question/photo-candidates";
pub(super) const THUMB: &str = "/api/question/photo-thumbnail";

pub(super) fn require_local(device: &Value) -> Result<()> {
    if device["id"] == "local" {
        Ok(())
    } else {
        Err(ApiError {
            status: 403,
            message: "补收照片只能在电脑上操作".into(),
        })
    }
}

fn digest(value: &str) -> Result<String> {
    if value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(bad("请选择候选列表中的照片（SHA-256）"))
    }
}

fn question(db: &Connection, id: i64) -> Result<Value> {
    rows(db, "SELECT * FROM questions WHERE id=?", [id])?
        .pop()
        .ok_or_else(not_found)
}

struct Known {
    originals: BTreeSet<String>,
    sizes: BTreeSet<u64>,
    unknown_size: bool,
    // A retry on a sent source must also recognize photos attached to its makeup tickets.
    imported: BTreeMap<String, i64>,
}

impl Known {
    fn load(db: &Connection, settings: &Settings, id: i64) -> Result<Self> {
        let key = format!("cache_photo_imports:{id}");
        let mut known = Self {
            originals: BTreeSet::new(),
            sizes: BTreeSet::new(),
            unknown_size: false,
            imported: kv(db, &key)?
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default(),
        };
        let originals = settings.home.join("originals");
        let previews = settings.home.join("photo-previews");
        let records = settings.home.join("record-images");
        let cache = Path::new(
            settings.values["wecom_cache_root"]
                .as_str()
                .unwrap_or_default(),
        );
        for row in rows(
            db,
            "SELECT image_path FROM messages WHERE question_id=? AND kind='image' AND role='student'",
            [id],
        )? {
            let path = Path::new(string(&row, "image_path"));
            if path.parent() == Some(&originals)
                && let Some(hash) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| digest(s).ok())
            {
                known.originals.insert(hash);
                if let Ok(m) = fs::symlink_metadata(path)
                    && m.is_file()
                {
                    known.sizes.insert(m.len());
                } else {
                    known.unknown_size = true;
                }
            } else if let Some(root) = [
                originals.as_path(),
                previews.as_path(),
                records.as_path(),
                cache,
            ]
            .into_iter()
            .find(|root| root.is_absolute() && path.starts_with(root))
                && let Some((hash, size)) = files::identity(root, path)
            {
                known.originals.insert(hash);
                known.sizes.insert(size);
            }
        }
        Ok(known)
    }
    fn contains(&self, hash: &str) -> bool {
        self.originals.contains(hash) || self.imported.contains_key(hash)
    }
}

fn window(app: &Workbench, id: i64, known: &Known) -> Result<Window> {
    let row = question(app.store.connection(), id)?;
    let created =
        event_timestamp_value(&row["created_at"]).ok_or_else(|| bad("工单没有有效的收题时间"))?;
    Window::scan(&app.settings, known, created as i64)
}

pub(super) fn get(app: &Workbench, query: &str, thumb: bool) -> Result<Reply> {
    let mut id = None;
    let mut wanted = None;
    let mut size = None;
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "id" if id.is_none() => id = Some(v.parse::<i64>().map_err(|_| bad("工单编号无效"))?),
            "sha256" if thumb && wanted.is_none() => wanted = Some(digest(&v)?),
            "size" if thumb && size.is_none() => {
                size = Some(v.parse::<u64>().map_err(|_| bad("文件大小无效"))?)
            }
            _ => return Err(bad("无效的补收照片参数")),
        }
    }
    let id = id.ok_or_else(|| bad("缺工单编号"))?;
    if thumb && wanted.is_none() {
        return Err(bad("缺照片 SHA-256"));
    }
    let known = Known::load(app.store.connection(), &app.settings, id)?;
    let cache = window(app, id, &known)?;
    let mut seen = BTreeSet::new();
    let mut items: Vec<Value> = vec![];
    let mut previews: Vec<(f64, Vec<u8>)> = vec![];
    for photo in cache.photos(size) {
        if known.contains(&photo.digest)
            || wanted.as_ref().is_some_and(|s| s != &photo.digest)
            || !seen.insert(photo.digest.clone())
        {
            continue;
        }
        let Ok(image) = photo.decode() else { continue };
        if thumb {
            let mut buf = Cursor::new(Vec::new());
            image
                .thumbnail(256, 256)
                .to_rgb8()
                .write_to(&mut buf, ImageFormat::Jpeg)
                .map_err(failure)?;
            return Ok(Reply {
                status: 200,
                mime: "image/jpeg",
                bytes: buf.into_inner(),
            });
        }
        let (w, h) = image.dimensions();
        // Only byte-identical files are hidden. A matching small preview is a hint for the operator.
        let preview = image.thumbnail_exact(16, 16).to_rgb8().into_raw();
        let aspect = f64::from(w) / f64::from(h);
        let mut variant = false;
        for (i, (ratio, pixels)) in previews.iter().enumerate() {
            if (ratio / aspect - 1.0).abs() <= 0.015
                && pixels
                    .iter()
                    .zip(&preview)
                    .map(|(a, b)| usize::from(a.abs_diff(*b)))
                    .sum::<usize>()
                    <= 4 * preview.len()
            {
                variant = true;
                items[i]["size_variant"] = true.into();
            }
        }
        previews.push((aspect, preview));
        items.push(
            json!({"sha256":photo.digest,"saved_at":photo.at,"size":photo.bytes.len(),
            "width":w,"height":h,"size_variant":variant}),
        );
    }
    if thumb {
        return Err(not_found());
    }
    Ok(Reply::json(json!({"items":items})))
}

fn makeup(tx: &Transaction<'_>, row: &Value, rt: &Runtime) -> Result<i64> {
    let id = row["id"].as_i64().ok_or_else(not_found)?;
    let words = rows(
        tx,
        "SELECT id FROM messages WHERE question_id=? AND role='student' AND kind='text' ORDER BY id",
        [id],
    )?;
    let words: Vec<_> = words.iter().map(|p| &p["id"]).collect();
    let context = json!({"scope":"specific","photo_makeup_of":id,"source_question_ids":[id]});
    tx.execute("INSERT INTO questions(group_name,student,status,created_at,updated_at,ack_state,ack_at,context_plan)
        VALUES(?,?,'READY',?,?,'SENT',?,?)",params![string(row,"group_name"),string(row,"student"),
        stamp(rt),time(rt),row["ack_at"].as_f64().unwrap_or(time(rt)),context.to_string()])?;
    let child = tx.last_insert_rowid();
    put(
        tx,
        &format!("photo_sources:{child}"),
        &json!({"source":id,"words":words,"images":[],"background":true}),
    )?;
    put(tx, &format!("deadline_from:{child}"), &json!(time(rt)))?;
    Ok(child)
}

struct Prepared {
    path: PathBuf,
    text: std::result::Result<String, String>,
    fingerprint: String,
}

pub(super) fn add(
    app: &mut Workbench,
    body: &Value,
    rt: &Runtime,
    host: &mut dyn Host,
) -> Result<Value> {
    if body.as_object().is_none_or(|o| {
        o.keys()
            .any(|k| !matches!(k.as_str(), "id" | "action" | "photos"))
    }) {
        return Err(bad("无效的补收照片参数"));
    }
    let id = body["id"].as_i64().ok_or_else(|| bad("工单编号无效"))?;
    let mut selected = vec![];
    for value in body["photos"].as_array().ok_or_else(|| bad("请选择照片"))? {
        let hash = digest(value.as_str().unwrap_or_default())?;
        if !selected.contains(&hash) {
            selected.push(hash);
        }
    }
    if selected.is_empty() {
        return Err(bad("请至少选择一张照片"));
    }
    let db = app.store.connection();
    question(db, id)?;
    let known = Known::load(db, &app.settings, id)?;
    let missing: BTreeSet<_> = selected
        .iter()
        .filter(|s| !known.contains(s))
        .cloned()
        .collect();
    let mut prepared = BTreeMap::new();
    if !missing.is_empty() {
        let cache = window(app, id, &known)?;
        for photo in cache.selected(&missing)? {
            let photo = photo?;
            let image = photo.decode()?;
            #[cfg(all(windows, feature = "native-ocr"))]
            let fingerprint = crate::cursor::chat::dhash(&image.thumbnail(256, 256).to_rgb8(), 16);
            #[cfg(not(all(windows, feature = "native-ocr")))]
            let fingerprint = {
                drop(image);
                String::new()
            };
            let ext = if photo.format == ImageFormat::Png {
                "png"
            } else {
                "jpg"
            };
            let path = crate::originals::retain_bytes(&photo.bytes, Some(ext), &app.settings.home)
                .map_err(failure)?;
            let text = host.original_text(&path);
            prepared.insert(
                photo.digest,
                Prepared {
                    path,
                    text,
                    fingerprint,
                },
            );
        }
    }
    // Scan and OCR outside the writer lock. Decide delivery state and deduplicate again atomically.
    let tx = app
        .store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = question(&tx, id)?;
    let mut known = Known::load(&tx, &app.settings, id)?;
    let previous = selected
        .iter()
        .find_map(|s| known.imported.get(s).copied())
        .unwrap_or(id);
    selected.retain(|s| !known.contains(s));
    if selected.is_empty() {
        return Ok(json!({"new_id":previous,"added":0}));
    }
    if selected.iter().any(|s| !prepared.contains_key(s)) {
        return Err(bad("照片已不在这张工单的候选列表中，请刷新后重选"));
    }
    let pending = kv(&tx, &format!("delivery_pending:{id}"))?;
    let sending = matches!(string(&row, "status"), "SENT" | "SENDING")
        || row["sent_segments"].as_i64().unwrap_or_default() > 0
        || pending
            .as_ref()
            .is_some_and(|p| truthy(p) && p["kind"] != "ack");
    let target = if sending {
        makeup(&tx, &row, rt)?
    } else {
        question::reset_plan(&tx, id, time(rt))?;
        question::restart_deadline(
            &tx,
            id,
            time(rt),
            pending.as_ref().is_some_and(|p| p["kind"] == "ack"),
        )?;
        id
    };
    let group = string(&row, "group_name");
    let at = stamp(rt);
    for hash in &selected {
        let p = &prepared[hash];
        let path = p.path.to_string_lossy();
        let msg = StudentMessage {
            group,
            sender: string(&row, "student"),
            kind: "image",
            text: p.text.as_deref().unwrap_or_default(),
            image_path: Some(&path),
            fingerprint: &p.fingerprint,
            quoted_json: None,
        };
        record_part(&tx, &msg, target, &at)?;
        if let Err(e) = &p.text {
            crate::cursor::delivery::event(
                &tx,
                &at,
                "WARN",
                &format!("补收的照片暂时未能识别文字，已保留原图（{e}）"),
                &json!({"id":target,"group_name":group}),
            )
            .map_err(failure)?;
        }
        known.imported.insert(hash.clone(), target);
    }
    put(
        &tx,
        &format!("cache_photo_imports:{id}"),
        &json!(known.imported),
    )?;
    let mut note = format!("工作台补收 {} 张照片到 #{id}", selected.len());
    if sending {
        note.push_str(&format!("，另建 #{target} 只补讲新增照片"));
    }
    event(&tx, rt, &note, Some(target), Some(group))?;
    tx.commit()?;
    Ok(json!({"new_id":target,"added":selected.len()}))
}
