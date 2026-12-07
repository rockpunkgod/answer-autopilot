use super::*;
use answer_vision::{cache::OriginalMatcher, photos};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

// Reviewed thumbnail pairs: normal repeats <= 0.090, mismatches 0.188–0.219.
const CONFLICT: f32 = 0.14;
const WINNING_MARGIN: f32 = 0.05;
const MISSING: &str = "这几张照片的原图没取到";
pub(super) const REQUEST: &str = "有几张照片的原图我这边没收到，麻烦把这几张再发一次。";

struct Page {
    id: i64,
    previous: Option<PathBuf>,
    original: Option<PathBuf>,
    marker: Option<Value>,
    thumb: Option<image::RgbImage>,
    signature: Vec<f32>,
    rechecked: bool,
}

impl Page {
    fn load_thumb(&mut self, thumbs: &Path) {
        if self.thumb.is_none() {
            self.thumb = photos::load(&thumbs.join(format!("{}.png", self.id))).ok();
            if let Some(thumb) = &self.thumb {
                self.signature = photos::signature(thumb, (80, 80));
            }
        }
    }
}

fn trusted(path: &Path, thumb: &image::RgbImage, home: &Path) -> Option<PathBuf> {
    let kept = crate::originals::retain_original(path, home).ok()?;
    let image = photos::load(&kept).ok()?;
    photos::same_picture(&image, thumb).then_some(kept)
}

fn claims(pages: &[Page]) -> BTreeMap<PathBuf, Vec<usize>> {
    let mut claims = BTreeMap::<PathBuf, Vec<usize>>::new();
    for (i, page) in pages.iter().enumerate() {
        if let Some(path) = &page.original {
            claims.entry(path.clone()).or_default().push(i);
        }
    }
    claims
}

fn conflicting(pages: &mut [Page], group: &[usize], thumbs: &Path) -> bool {
    if group.len() < 2 {
        return false;
    }
    for &i in group {
        pages[i].load_thumb(thumbs);
    }
    group.iter().enumerate().any(|(n, &i)| {
        pages[i].thumb.is_some() && group[..n].iter().any(|&j| {
            pages[j].thumb.is_some()
                && photos::distance(&pages[i].signature, &pages[j].signature) > CONFLICT
        })
    })
}

// Image I/O and OCR run outside the write lock. All changes for a revision
// publish together before any catalog, cached grading or model input is built.
pub(super) fn check(
    store: &mut Store,
    row: &mut Value,
    thumbs: &Path,
    home: &Path,
    root: &Path,
    hours: i64,
    mut read_text: impl FnMut(&Path) -> String,
) -> WorkResult<bool> {
    let id = qid(row)?;
    let messages = rows(store.connection(),
        "SELECT m.id,m.image_path,k.value FROM messages m LEFT JOIN kv k
         ON k.key='unverified_original:'||m.id WHERE m.question_id=? AND m.kind='image' ORDER BY m.id",
        [id])?;
    let mut pages = Vec::new();
    for msg in messages {
        let previous = msg["image_path"].as_str().map(PathBuf::from);
        let marker = msg["value"].as_str().map(|_| parsed(&msg["value"]));
        let original = previous.clone().filter(|p| marker.is_none() && !p.as_os_str().is_empty());
        pages.push(Page { id: qid(&msg)?, previous, original, marker, thumb: None,
            signature: Vec::new(), rechecked: false });
    }

    let matcher = OriginalMatcher::default();
    let when = Local::now();
    for (old, group) in claims(&pages) {
        if !conflicting(&mut pages, &group, thumbs) {
            continue;
        }
        for i in group {
            let page = &mut pages[i];
            page.rechecked = true;
            page.original = page.thumb.as_ref().and_then(|thumb| {
                matcher.find_original(thumb, root, when, hours).as_deref()
                    .into_iter().chain(std::iter::once(old.as_path()))
                    .find_map(|candidate| trusted(candidate, thumb, home))
            });
        }
    }

    // Only an independently supplied original or a changed refill may release a marker.
    if pages.iter().any(|p| p.marker.is_some()) {
        let available: BTreeSet<_> = pages.iter().filter_map(|p| p.original.clone()).collect();
        for page in pages.iter_mut().filter(|p| p.marker.is_some()) {
            page.load_thumb(thumbs);
            let Some(thumb) = &page.thumb else { continue };
            let rejected = page.marker.as_ref().and_then(Value::as_str).map(Path::new);
            let candidates: BTreeSet<_> = available.iter().chain(&page.previous)
                .filter(|p| !p.as_os_str().is_empty() && Some(p.as_path()) != rejected)
                .filter_map(|p| trusted(p, thumb, home)).collect();
            if candidates.len() == 1 {
                page.original = candidates.into_iter().next();
            }
        }
    }
    if !pages.iter().any(|p| p.rechecked || (p.marker.is_some() && p.original.is_some())) {
        return Ok(true);
    }

    // Rematching, refills and resends can converge on the same retained file
    // even when those messages originally belonged to different groups.
    for (path, group) in claims(&pages) {
        if !conflicting(&mut pages, &group, thumbs) {
            continue;
        }
        let winner = photos::load(&path).ok().and_then(|image| {
            let signature = photos::signature(&image, (80, 80));
            let mut ranked: Vec<_> = group.iter().copied().filter(|&i| pages[i].thumb.is_some())
                .map(|i| (photos::distance(&signature, &pages[i].signature), i)).collect();
            ranked.sort_by(|a, b| a.0.total_cmp(&b.0));
            (ranked[1].0 - ranked[0].0 >= WINNING_MARGIN).then_some(ranked[0].1)
        });
        for i in group {
            if Some(i) != winner {
                pages[i].original = None;
                pages[i].rechecked |= pages[i].marker.is_none();
            }
        }
    }
    let mut changes = BTreeMap::<_, Vec<_>>::new();
    for page in pages {
        if !page.rechecked && !(page.marker.is_some() && page.original.is_some()) {
            continue;
        }
        let text = page.original.as_deref().map(&mut read_text).unwrap_or_else(|| MISSING.into());
        changes.entry(page.previous).or_default().push((page.id, page.original, text));
    }
    if changes.is_empty() {
        return Ok(true);
    }
    let tx = store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "UPDATE questions SET status='READY',updated_at=?,plan=NULL,context_plan=NULL,grading=NULL,
        search_result=NULL,intent_result=NULL,kind=NULL,targets=NULL
        WHERE id=? AND status=? AND updated_at IS ?",
        params![now(), id, s(&row["status"]), row["updated_at"].as_f64()],
    )? == 0
    {
        return Ok(false);
    }
    for (old, edits) in changes {
        let count = edits.len();
        let resolved = edits.iter().filter(|(_, path, _)| path.is_some()).count();
        let old = old.as_deref().map(Path::to_string_lossy);
        for (mid, path, text) in edits {
            if tx.execute("UPDATE messages SET image_path=?,text=? WHERE id=? AND question_id=? AND image_path IS ?",
                params![path.as_deref().map(Path::to_string_lossy),text,mid,id,old])? == 0 { return Ok(false); }
            let key = format!("unverified_original:{mid}");
            if path.is_some() {
                tx.execute("DELETE FROM kv WHERE key=?", [key])?;
            } else {
                put(&tx, &key, &json!(old))?;
            }
        }
        event(
            &tx,
            &iso(),
            "WARN",
            &format!("缩略图明显不同却共用原图；重新核实 {resolved}/{count} 张，其余请学生补发"),
            row,
        )?;
    }
    *row = rows(&tx, "SELECT * FROM questions WHERE id=?", [id])?
        .pop()
        .ok_or("找不到工单")?;
    tx.commit()?;
    Ok(true)
}

pub(super) fn exclude_missing(store: &Store, q: &mut Value) -> WorkResult<()> {
    let id = qid(q)?;
    let mut sources = BTreeSet::from([id]);
    sources.extend(items(&q["history"]).iter().filter_map(|r| r["id"].as_i64()));
    sources.extend(
        items(&q["image_catalog"])
            .iter()
            .filter_map(|r| r["question_id"].as_i64()),
    );
    let marked = rows(
        store.connection(),
        "SELECT m.id,m.question_id FROM messages m JOIN kv k ON k.key='unverified_original:'||m.id
         WHERE m.question_id IN (SELECT value FROM json_each(?)) ORDER BY m.id",
        [json!(sources).to_string()],
    )?;
    let mut lost: BTreeSet<_> = marked.iter().filter_map(|p| p["id"].as_i64()).collect();
    if lost.is_empty() {
        return Ok(());
    }
    q["missing_originals"] = json!(
        marked
            .iter()
            .filter(|p| p["question_id"] == id
                || items(&q["writing_recheck_photos"]).contains(&p["id"]))
            .map(|p| &p["id"])
            .collect::<Vec<_>>()
    );
    let crops: Vec<_> = items(&q["image_catalog"])
        .iter()
        .filter(|p| {
            p["crop_source_id"]
                .as_i64()
                .is_some_and(|mid| lost.contains(&mid))
        })
        .filter_map(|p| p["id"].as_i64())
        .collect();
    lost.extend(crops);
    let saved = truthy(&q["context_plan"]["catalog_ids"]);
    let mut numbers = HashMap::new();
    if let Some(catalog) = q["image_catalog"].as_array_mut() {
        catalog.retain(|p| !lost.contains(&p["id"].as_i64().unwrap_or_default()));
        for (i, p) in catalog.iter_mut().enumerate() {
            if !saved {
                p["image_number"] = (i + 1).into();
            }
            if let (Some(mid), Some(n)) = (p["id"].as_i64(), p["image_number"].as_u64()) {
                numbers.insert(mid, n);
            }
        }
    }
    let clean = |parts: &mut Value| {
        if let Some(parts) = parts.as_array_mut() {
            parts.retain(|p| !lost.contains(&p["id"].as_i64().unwrap_or_default()));
            for p in parts {
                if let Some(number) = p["id"].as_i64().and_then(|mid| numbers.get(&mid)) {
                    p["image_number"] = (*number).into();
                }
            }
        }
    };
    clean(&mut q["parts"]);
    if let Some(history) = q["history"].as_array_mut() {
        for earlier in history {
            clean(&mut earlier["parts"]);
        }
    }
    if let Some(recheck) = q["writing_recheck_photos"].as_array_mut() {
        recheck.retain(|mid| !mid.as_i64().is_some_and(|id| lost.contains(&id)));
    }
    Ok(())
}

pub(super) fn request_only(store: &Store, row: &Value, status: &str, ack: bool) -> WorkResult<()> {
    let tx = store.connection().unchecked_transaction()?;
    let id = qid(row)?;
    if tx.execute("UPDATE questions SET status='ANSWERED',kind='请补发原图',answer=?,answer_messages=NULL,
        summary='',check_note=?,ack_state=CASE WHEN ack_state IN ('SENT','FAILED') THEN ack_state ELSE ? END
        WHERE id=? AND status=? AND updated_at IS ?",params![REQUEST,MISSING,if ack {"DUE"} else {"SKIPPED"},id,status,row["updated_at"].as_f64()])? != 0 {
        put(&tx,&format!("incomplete:{id}"),&json!({"at":now(),"gaps":["原图"]}))?;
        event(&tx,&iso(),"INFO","缺少已核实的题面，已安排请学生补发原图",row)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests;
