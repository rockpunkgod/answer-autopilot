//! Resolve this exact model's original-photo grade, including upgrades to an older saved reading.
use crate::{
    bottom,
    checked_papers::{self, extend, rows, text, truthy},
    cloze_table, desk,
    detector::PageOcr,
    grade_inputs,
    grade_read::{self, Ask},
    grading, ink, mark_geometry,
    photos::{self, PhotoResult},
    reading_frame, reading_ink, stacked_margin,
};
use image::RgbImage;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, Instant},
};
mod source;
pub(crate) use source::Source;

pub struct Grader<'a> {
    pub home: &'a Path,
    pub model: &'a str,
    pub timeout: Duration,
    pub has_key: bool,
    pub max_attempts: u64,
    pub verified: &'a Value,
    pub cloze: &'a Value,
    pub ask: &'a Ask<'a>,
    pub warn: &'a (dyn Fn(&str) + Sync),
}
pub fn source_key(digest: &str, model: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("grade-v27-printed-blank-crops:{model}:{digest}"))
    )
}
fn failed(row: &mut Value, previous: &Value, error: String, limit: u64) {
    if error == "GRADE_SOURCE_CHANGED" {
        let prior = if previous["error"] == error {
            previous["attempt"].as_u64().unwrap_or(0)
        } else {
            0
        };
        row["attempt"] = prior.saturating_add(1).into();
    }
    let transient =
        retryable(&error) || unnumbered_once(&error, row["attempt"].as_u64().unwrap_or(0));
    let exhausted = row["attempt"].as_u64().unwrap_or(0) >= limit.max(1);
    extend(
        row,
        &json!({"status":"FAILED","error":error,"retryable":transient&&!exhausted}),
    );
    if transient {
        row["retry_exhausted"] = exhausted.into();
    }
}

pub(crate) fn retryable(error: &str) -> bool {
    matches!(
        error,
        "GRADE_SOURCE_CHANGED"
            | "U2_INCOMPLETE_STREAM"
            | "EMPTY_COMPLETION"
            | "TimeoutError"
            | "URLError"
            | "KeyError"
            | "DEEPSEEK_FAILED"
            | "JSONDecodeError"
            | "U2_RETRY_WINDOW_EXPIRED"
            | "U2_FAILED"
    ) || error.starts_with("U2_INVALID")
        || error
            .strip_prefix("HTTP_")
            .and_then(|v| v.parse::<u16>().ok())
            .is_some_and(|c| c >= 500 || matches!(c, 408 | 425 | 429))
}
/// A page without printed numbers gives unnumbered rows every time, so such a reply is asked
/// once more and then treated as final; a one-off reply that merely left the numbers out still
/// gets its retry (AA-046).
pub(crate) fn unnumbered_once(error: &str, attempt: u64) -> bool {
    error == "U2_UNNUMBERED_ITEMS" && attempt < 2
}
pub(crate) fn lock_for(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> =
        LazyLock::new(Default::default);
    let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(lock) = locks.get(path).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(Mutex::new(()));
    locks.insert(path.to_owned(), Arc::downgrade(&lock));
    lock
}
pub(crate) fn save(path: &Path, data: &Value) -> PhotoResult<()> {
    let (mut file, target) = photos::stage_beside(path)?;
    serde_json::to_writer(&mut file, data)?;
    file.flush()?;
    file.persist(target)?;
    Ok(())
}

pub(crate) fn original_ink(
    ocr: &mut PageOcr,
    image: &RgbImage,
) -> PhotoResult<(ink::Ink, Option<desk::Evidence>)> {
    let mut ink = ink::detect(image)?;
    let desk = desk::recover(ocr, image, &mut ink)?;
    Ok((ink, desk))
}
fn needs_frame(ocr: &mut PageOcr, prior: &Value, source: &Source<'_>) -> PhotoResult<bool> {
    if !reading_ink::unread_reading(prior) {
        return Ok(false);
    }
    let thumb = photos::thumbnail(&source.decode()?, 2048);
    let (ink, _) = original_ink(ocr, &thumb)?;
    if ink.colour != "红" || reading_ink::detached_marks(&ink.mask, &[])?.is_empty() {
        return Ok(false);
    }
    let image = source.upright(ocr)?;
    let (ink, _) = original_ink(ocr, image)?;
    Ok(!reading_ink::framed_rows(ocr, image, &ink, &ink::red_marks(&ink.mask)?)?.is_empty())
}
pub(crate) fn add_warning(v: &mut Value, note: &str) {
    let mut existing = rows(&v["mark_warnings"]).to_vec();
    if !existing.contains(&json!(note)) {
        existing.push(note.into());
    }
    v["mark_warnings"] = existing.into();
}
fn pending(prior: &Value) -> Value {
    let mut v = prior.clone();
    v["reused"] = true.into();
    add_warning(
        &mut v,
        "题区另有彩笔，旧看图只读到了页眉。保留已读题面，题内批改留待复核。",
    );
    v
}
fn verify_saved(ocr: &mut PageOcr, prior: &mut Value, source: &Source<'_>) -> PhotoResult<bool> {
    if !mark_geometry::needs_saved_check(prior) {
        return Ok(false);
    }
    let image = source.upright(ocr)?;
    let (ink, _) = original_ink(ocr, image)?;
    let mut boxes = ink::red_marks(&ink.mask)?;
    if truthy(&prior["reading_frame_added"]) {
        boxes.extend(
            reading_ink::framed_rows(ocr, image, &ink, &boxes)?
                .into_values()
                .flat_map(|r| r.boxes),
        );
    }
    boxes.extend(
        serde_json::from_value::<Vec<ink::BoxRect>>(prior["bottom_ink_boxes"].clone())
            .unwrap_or_default(),
    );
    mark_geometry::verify(ocr, prior, image, &ink.mask, ink.colour, &boxes)?;
    prior["mark_geometry_checked"] = mark_geometry::CHECK_VERSION.into();
    Ok(true)
}
fn restore_bottom(ocr: &mut PageOcr, record: &mut Value, source: &Source<'_>) -> PhotoResult<bool> {
    if truthy(&record["bottom_ink_checked"])
        || !rows(&record["materials"])
            .iter()
            .any(|g| matches!(text(&g["type"]), "阅读理解" | "其他"))
    {
        return Ok(false);
    }
    let image = source.upright(ocr)?;
    let (ink, _) = original_ink(ocr, image)?;
    let found = bottom::find(ocr, image, &ink)?;
    let first = record["red_marks"].as_i64().unwrap_or(0) + 1;
    bottom::apply(record, found.as_ref(), first);
    Ok(true)
}
fn restore_desk(
    ocr: &mut PageOcr,
    record: &mut Value,
    source: &Source<'_>,
    digest: &str,
    bank: &Value,
) -> PhotoResult<bool> {
    if record["desk_ink_checked"] == 2 || !truthy(&record["desk_ink"]) && record["red_marks"] != 2 {
        return Ok(false);
    }
    let legacy = record.get("desk_ink").is_none();
    let info = if truthy(&record["desk_ink"]) {
        Some(desk::Evidence::from_record(&record["desk_ink"])?)
    } else {
        let image = source.upright(ocr)?;
        original_ink(ocr, image)?.1
    };
    if let Some(info) = info {
        desk::reconcile(record, bank, digest, &info, legacy);
    }
    record["desk_ink_checked"] = 2.into();
    Ok(true)
}
impl Grader<'_> {
    fn save(&self, path: &Path, record: &Value) {
        if let Err(e) = save(path, record) {
            (self.warn)(&format!("看图记录暂时无法保存，继续使用已读材料：{e}"));
        }
    }
    fn checked(
        &self,
        ocr: &mut PageOcr,
        record: &mut Value,
        source: &Source<'_>,
        key: &str,
        digest: &str,
        allow: bool,
        deadline: Option<Instant>,
        prior: bool,
    ) -> bool {
        let mut changed = false;
        if prior && let Err(e) = verify_saved(ocr, record, source) {
            (self.warn)(&format!("缓存笔迹几何复核未完成，保留已有材料：{e}"));
        }
        let stacked = |ocr: &mut PageOcr, v: &mut Value| {
            stacked_margin::review_source(
                ocr,
                v,
                source,
                self.home,
                key,
                allow,
                self.timeout,
                deadline,
                |prompt, image, time| {
                    Ok(grading::response_json(&(self.ask)(
                        &grade_inputs::messages(prompt, &grade_inputs::url(image, 92, 1.)?),
                        Some("low"),
                        Some(time),
                        1,
                    )?)?)
                },
            )
        };
        if prior {
            match stacked(ocr, record) {
                Ok(value) => changed |= value,
                Err(e) => (self.warn)(&format!("跨行红笔复读未完成：{e}")),
            }
        }
        match restore_bottom(ocr, record, source) {
            Ok(value) => changed |= value,
            Err(e) => {
                add_warning(record, "页底笔迹复核暂未完成，保留已有卷面记录。");
                (self.warn)(&format!("页底笔迹复核暂未完成：{e}"));
            }
        }
        if !prior {
            match stacked(ocr, record) {
                Ok(value) => changed |= value,
                Err(e) => (self.warn)(&format!("跨行红笔复读未完成：{e}")),
            }
        }
        // A page with no applicable margin reading keeps its previous inspection state.
        match crate::margin_ink::review_source(ocr, record, source, key, self, allow, deadline) {
            Ok(value) => changed |= value,
            Err(e) => {
                add_warning(record, "卷面笔迹复核未完成，保留已有材料。");
                (self.warn)(&format!("卷面笔迹复核未完成：{e}"));
            }
        }
        match mark_geometry::cloze_margin(ocr, record, source) {
            Ok(value) => changed |= value,
            Err(e) => (self.warn)(&format!("完形选项行笔迹复核暂未完成，保留原记录：{e}")),
        }
        match restore_desk(ocr, record, source, digest, self.verified) {
            Ok(value) => changed |= value,
            Err(e) => (self.warn)(&format!("纸外笔杆复核未完成：{e}")),
        }
        changed
    }
    fn fresh(&self, ocr: &mut PageOcr, image: &RgbImage) -> PhotoResult<Value> {
        match cloze_table::reading::read(ocr, image, self.ask) {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => (),
            Err(e) => (self.warn)(&format!("完形选项表未能单独读完，改用整页原图：{e}")),
        }
        let prep = grade_inputs::prepare(ocr, image)?;
        let mut result = grade_read::read_looks(ocr, image, &prep, self.ask)?;
        let mut first = prep.first_bottom_id;
        let mut boxes = prep.boxes.clone();
        if !prep.frame.is_empty() {
            reading_frame::read(
                &mut result,
                image,
                &prep.marks.mask,
                &prep.frame,
                boxes.len() + 1,
                self.ask,
                self.timeout,
                None,
            )?;
            boxes.extend(prep.frame.values().flat_map(|v| v.boxes.iter().copied()));
            first = boxes.len() + 1;
        }
        match mark_geometry::verify(
            ocr,
            &mut result,
            image,
            &prep.marks.mask,
            prep.marks.colour,
            &boxes,
        ) {
            Ok(()) => result["mark_geometry_checked"] = mark_geometry::CHECK_VERSION.into(),
            Err(e) => (self.warn)(&format!("本页批改位置暂未完成复核：{e}")),
        }
        bottom::apply(&mut result, prep.bottom.as_ref(), first as i64);
        Ok(result)
    }
    fn picture(
        &self,
        ocr: &mut PageOcr,
        source: &Source<'_>,
        digest: &str,
        key: &str,
        cache_only: bool,
        retry: Option<Instant>,
        margin: Option<Instant>,
    ) -> PhotoResult<Option<Value>> {
        if let Some(v) = checked_papers::page_grade(self.verified, digest) {
            return Ok(Some(v));
        }
        let file = self.home.join("u2-grade").join(format!("{key}.json"));
        let lock = lock_for(&file);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut old = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        let reusable = source.reusable(&old)?;
        let refresh = reusable && needs_frame(ocr, &old, source)?;
        let mut record = if reusable && !refresh {
            match verify_saved(ocr, &mut old, source) {
                Ok(true) => self.save(&file, &old),
                Ok(false) => (),
                Err(e) => (self.warn)(&format!("已有图的批改位置暂未完成复核：{e}")),
            }
            old["reused"] = true.into();
            old
        } else if cache_only || retry.is_some_and(|d| d <= Instant::now()) {
            if !refresh {
                return Ok(None);
            }
            pending(&old)
        } else {
            let start = Instant::now();
            let image = source.upright(ocr)?;
            let mut frame_only = false;
            if refresh {
                let (ink, _) = original_ink(ocr, image)?;
                let boxes = ink::red_marks(&ink.mask)?;
                let frame = reading_ink::framed_rows(ocr, image, &ink, &boxes)?;
                if !frame.is_empty() {
                    reading_frame::read(
                        &mut old,
                        image,
                        &ink.mask,
                        &frame,
                        boxes.len() + 1,
                        self.ask,
                        self.timeout,
                        retry,
                    )?;
                    self.save(&file, &old);
                    frame_only = true;
                }
            }
            if frame_only {
                old["reused"] = false.into();
                old
            } else {
                match self.fresh(ocr, image) {
                    Err(_) if refresh => pending(&old),
                    Err(e) => return Err(e),
                    Ok(mut v) => {
                        extend(
                            &mut v,
                            &json!({"status":"GRADED","seconds":(start.elapsed().as_secs_f64()*10.).round_ties_even()/10.,"model":self.model,"sparse_red_checked":true}),
                        );
                        self.save(&file, &v);
                        v["reused"] = false.into();
                        v
                    }
                }
            }
        };
        if self.checked(
            ocr,
            &mut record,
            source,
            key,
            digest,
            !cache_only,
            margin.or(retry),
            false,
        ) {
            self.save(&file, &record);
        }
        Ok(Some(checked_papers::reviewed_ink(
            self.verified,
            digest,
            &record,
        )))
    }
    pub fn one(
        &self,
        ocr: &mut PageOcr,
        part: &Value,
        previous: &Value,
        deadline: Option<Instant>,
    ) -> Value {
        let mut row = json!({"image":part["image_number"],"message_id":part["id"],"question_id":part["question_id"],"status":"NO_ORIGINAL","materials":[],"note":""});
        let path = Path::new(text(&part["image_path"]));
        if part["_grade_sha256"].as_str().is_none() && !path.is_file() {
            row["error"] = "只有聊天缩略图，看不清字".into();
            return row;
        }
        let mut prepare = |row: &mut Value| -> PhotoResult<()> {
            let source = Source::new(path);
            let digest = source.bind(part["_grade_sha256"].as_str())?;
            let key = source_key(&digest, self.model);
            row["source_key"] = key.clone().into();
            let prior = if previous["source_key"] == key {
                previous
            } else {
                &Value::Null
            };
            let reuse = source.reusable(prior)?;
            let refresh = reuse && needs_frame(ocr, prior, &source)?;
            let expired = || deadline.is_some_and(|d| d <= Instant::now());
            let numbered = |mut v: Value| {
                v["image"] = part["image_number"].clone();
                v
            };
            if refresh && (!self.has_key || expired()) {
                *row = numbered(pending(prior));
                return Ok(());
            }
            if reuse && !refresh {
                let mut saved = prior.clone();
                if let Some(v) = checked_papers::page_grade(self.verified, &digest) {
                    extend(&mut saved, &v);
                } else {
                    self.checked(
                        ocr,
                        &mut saved,
                        &source,
                        &key,
                        &digest,
                        self.has_key,
                        deadline,
                        true,
                    );
                    saved = checked_papers::reviewed_ink(self.verified, &digest, &saved);
                }
                saved["reused"] = true.into();
                *row = numbered(saved);
            } else {
                let failed = prior["status"] == "FAILED";
                let terminal = failed && !truthy(&prior["retryable"]);
                let attempt = prior["attempt"].as_u64().unwrap_or(0) + 1;
                row["attempt"] = attempt.into();
                let read = self.picture(
                    ocr,
                    &source,
                    &digest,
                    &key,
                    terminal || !self.has_key,
                    if failed || refresh { deadline } else { None },
                    deadline,
                );
                match read {
                    Err(_) if refresh => *row = numbered(pending(prior)),
                    Err(e) => return Err(e),
                    Ok(Some(v)) => {
                        if truthy(&v["reused"]) {
                            row["attempt"] = (attempt - 1).into();
                        }
                        extend(row, &v);
                    }
                    Ok(None) if refresh => *row = numbered(pending(prior)),
                    Ok(None) if failed => {
                        *row = numbered(prior.clone());
                        if !terminal && expired() {
                            row["retry_budget_expired"] = true.into();
                        }
                    }
                    Ok(None) => extend(
                        row,
                        &json!({"status":"MISSING_KEY","attempt":0,"error":"U2_API_KEY_MISSING"}),
                    ),
                }
            }
            checked_papers::cloze_marks(self.cloze, &digest, row);
            checked_papers::annotations::rebind(row, part);
            Ok(())
        };
        if let Err(e) = prepare(&mut row) {
            let error = e.to_string();
            failed(&mut row, previous, error, self.max_attempts);
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::{retryable, unnumbered_once};

    #[test]
    fn grade_cache_replaces_the_record_and_leaves_no_staging_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("u2-grade");
        let file = dir.join("page.json");
        super::save(&file, &serde_json::json!({"status":"PARTIAL"})).unwrap();
        let grade = serde_json::json!({"status":"GRADED", "materials":[]});
        super::save(&file, &grade).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            grade
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    /// Asking U2 again cannot add numbers a page never printed, so an unnumbered reply gets one
    /// more try and then stands (AA-046); broken or interrupted replies are retried as before.
    #[test]
    fn fs_vision_060_replaced_page_gets_a_bounded_fresh_attempt() {
        let mut prior = serde_json::json!({"error":"OTHER","attempt":9});
        for attempt in 1..=3 {
            let mut row = serde_json::json!({});
            super::failed(&mut row, &prior, "GRADE_SOURCE_CHANGED".into(), 3);
            assert_eq!(row["status"], "FAILED");
            assert_eq!(row["attempt"], attempt);
            assert_eq!(row["retryable"], attempt < 3);
            assert_eq!(row["retry_exhausted"], attempt == 3);
            prior = row;
        }
    }

    #[test]
    fn fs_vision_029_unnumbered_rows_are_retried_once() {
        assert!(!retryable("U2_UNNUMBERED_ITEMS"));
        assert!(unnumbered_once("U2_UNNUMBERED_ITEMS", 1));
        assert!(!unnumbered_once("U2_UNNUMBERED_ITEMS", 2));
        assert!(!unnumbered_once("U2_INVALID_ITEMS", 1));
        for error in [
            "U2_INVALID_ITEMS",
            "U2_INVALID_JSON",
            "U2_INCOMPLETE_STREAM",
            "HTTP_503",
        ] {
            assert!(retryable(error), "{error}");
        }
    }
}
