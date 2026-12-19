//! Recover a missing original or a clearer copy, first from the WeCom cache, then from its verified chat bubble.
use super::{
    chat::{self, ChatMessage},
    delivery::{self, Error, Result},
    desktop::DesktopWindow,
    fingerprint::hamming,
    ledger,
    navigation::{NativeNavigation, Screen},
    receipts,
    wecom::{self, Window},
};
use answer_vision::{paper, photos};
use chrono::{Local, SecondsFormat, TimeDelta};
use image::RgbImage;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub mod late;

fn error(s: &str) -> Error {
    Error::Navigation(s.into())
}
fn now() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn notice(db: &Connection, g: &str, level: &str, text: &str) -> Result<()> {
    delivery::event(db, &now(), level, text, &json!({"group_name":g}))
}
pub fn retain_photo(db: &Connection, g: &str, p: &Path, data: &Path) -> Result<Option<PathBuf>> {
    match crate::originals::retain_original(p, data) {
        Ok(path) => Ok(Some(path)),
        Err(e) => {
            let exists = p.is_file();
            let action = if exists {
                "先使用当前文件"
            } else {
                "保留缩略图，继续找回原图"
            };
            notice(
                db,
                g,
                "WARN",
                &format!("{g}：保存收到的图片时未能复制原文件，{action}（{e}）"),
            )?;
            Ok(exists.then(|| p.to_owned()))
        }
    }
}
pub fn quality(path: &Path) -> (u32, u64) {
    image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .zip(fs::metadata(path).ok())
        .map(|((w, h), m)| (w.max(h), m.len()))
        .unwrap_or_default()
}
pub fn persist_png(image: &RgbImage, dir: &Path) -> Result<PathBuf> {
    let name = format!("{:x}", Sha256::digest(image.as_raw()));
    let p = dir.join(format!("{}.png", &name[..24]));
    let (mut temp, target) = photos::stage_beside(&p).map_err(|e| error(&e.to_string()))?;
    image
        .write_to(temp.as_file_mut(), image::ImageFormat::Png)
        .map_err(|e| error(&e.to_string()))?;
    if let Err(e) = temp.persist_noclobber(&target) {
        if e.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error(&e.error.to_string()));
        }
    }
    Ok(p)
}
pub fn preview_photo(window: &RgbImage, thumb: &RgbImage) -> Result<Option<RgbImage>> {
    let (w, h) = (window.width(), window.height());
    if w == 0 || h == 0 {
        return Ok(None);
    }
    let mut colors = BTreeMap::new();
    for x in 0..w {
        for y in [0, h - 1] {
            *colors.entry(window.get_pixel(x, y).0).or_insert(0usize) += 1;
        }
    }
    for y in 0..h {
        for x in [0, w - 1] {
            *colors.entry(window.get_pixel(x, y).0).or_insert(0usize) += 1;
        }
    }
    let (&bg, _) = colors
        .iter()
        .max_by(|(a, n), (b, m)| n.cmp(m).then_with(|| b.cmp(a)))
        .unwrap();
    let mask = window
        .pixels()
        .map(|p| u8::from((0..3).any(|i| p[i].abs_diff(bg[i]) > 25)))
        .collect::<Vec<_>>();
    let pieces = chat::region::components(&mask, w as i32, h as i32, 3, None)?;
    let Some(biggest) = pieces
        .iter()
        .min_by_key(|c| -(i64::from(c.w) * i64::from(c.h)))
    else {
        return Ok(None);
    };
    let c = biggest;
    if c.w < 120 || c.h < 60 || f64::from(c.w * c.h) < 0.04 * f64::from(w) * f64::from(h) {
        return Ok(None);
    }
    let photo = image::imageops::crop_imm(window, c.x as u32, c.y as u32, c.w as u32, c.h as u32)
        .to_image();
    Ok(photos::same_picture(&photo, thumb).then_some(photo))
}
fn save_preview(handle: wecom::WindowId, thumb: &RgbImage, data: &Path) -> Result<Option<PathBuf>> {
    if !wecom::preview_windows().contains(&handle) {
        return Ok(None);
    }
    let Ok(shot) = Window::fixed(handle).capture() else {
        return Ok(None);
    };
    let p = shot.pixels;
    let image = RgbImage::from_raw(p.width as u32, p.height as u32, p.rgb)
        .ok_or_else(|| error("图片预览像素不完整"))?;
    preview_photo(&image, thumb)?
        .map(|im| persist_png(&im, &data.join("photo-previews")))
        .transpose()
}
pub fn download_photo(
    d: &mut DesktopWindow,
    nav: &NativeNavigation,
    s: &Screen,
    m: &ChatMessage,
    thumb: &RgbImage,
    data: &Path,
) -> Result<Option<PathBuf>> {
    let before = wecom::preview_windows()
        .into_iter()
        .collect::<BTreeSet<_>>();
    let result = (|| {
        let [l, t, r, b] = m.bounds;
        d.window
            .click(&s.frame, (((l + r) / 2) as f64, ((t + b) / 2) as f64), true)
            .map_err(error)?;
        let mut best = None;
        let mut score = (0, 0);
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(800));
            if let Some(p) =
                nav.matcher
                    .find_original(thumb, &nav.cache_root, Local::now(), nav.lookback_hours)
            {
                let q = quality(&p);
                if q.0 >= 1000 {
                    return Ok(Some(p));
                }
                if q > score {
                    score = q;
                    best = Some(p);
                }
            }
        }
        for handle in wecom::preview_windows() {
            if !before.contains(&handle) {
                if let Some(p) = save_preview(handle, thumb, data)? {
                    if quality(&p) > score {
                        return Ok(Some(p));
                    }
                }
            }
        }
        Ok(best)
    })();
    for h in wecom::preview_windows() {
        if !before.contains(&h) {
            wecom::close_window(h);
        }
    }
    std::thread::sleep(Duration::from_millis(500));
    result
}
#[derive(Clone)]
pub struct Pending {
    pub row: Value,
    pub thumb: Option<RgbImage>,
    pub upgrading: bool,
}
fn put(db: &mut Connection, key: &str, value: &Value) -> Result<()> {
    let tx = db.transaction()?;
    ledger::put(&tx, key, value)?;
    tx.commit()?;
    Ok(())
}
/// The file and OCR seam allows a private historical replay to retain its original receipt texts.
pub trait Photos {
    fn find(&mut self, thumb: &RgbImage) -> Option<PathBuf>;
    fn retain(
        &mut self,
        db: &Connection,
        g: &str,
        p: &Path,
        data: &Path,
    ) -> Result<Option<PathBuf>>;
    fn text(&mut self, p: &Path) -> Result<String>;
}
pub struct LocalPhotos<'a> {
    pub nav: &'a NativeNavigation,
    pub desktop: &'a DesktopWindow,
}
impl Photos for LocalPhotos<'_> {
    fn find(&mut self, thumb: &RgbImage) -> Option<PathBuf> {
        self.nav.matcher.find_original(
            thumb,
            &self.nav.cache_root,
            Local::now(),
            self.nav.lookback_hours,
        )
    }
    fn retain(
        &mut self,
        db: &Connection,
        g: &str,
        p: &Path,
        data: &Path,
    ) -> Result<Option<PathBuf>> {
        retain_photo(db, g, p, data)
    }
    fn text(&mut self, p: &Path) -> Result<String> {
        let mut ocr = self
            .desktop
            .ocr
            .lock()
            .map_err(|_| error("本地识图线程已退出"))?;
        paper::original_text(&mut ocr, p).map_err(|e| error(&e.to_string()))
    }
}
fn save(
    db: &Connection,
    g: &str,
    data: &Path,
    id: i64,
    p: &Path,
    photos: &mut impl Photos,
) -> Result<()> {
    if let Some(kept) = photos.retain(db, g, p, data)? {
        let text = photos.text(&kept)?;
        let changed = db.execute(
            "UPDATE messages SET image_path=?,text=? WHERE id=? AND image_path IS NULL",
            params![kept.to_string_lossy(), text, id],
        )?;
        if changed > 0 {
            notice(db, g, "INFO", &format!("{g}：已找回原图并重新识别"))?;
        }
    }
    Ok(())
}
fn upgrade(
    db: &Connection,
    g: &str,
    data: &Path,
    id: i64,
    p: Option<&Path>,
    photos: &mut impl Photos,
) -> Result<bool> {
    let previous: Option<String> = db
        .query_row("SELECT image_path FROM messages WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let before = previous
        .as_deref()
        .map(Path::new)
        .map(quality)
        .unwrap_or_default();
    let Some(p) =
        p.filter(|p| !p.to_string_lossy().contains("photo-previews") && quality(p) > before)
    else {
        return Ok(false);
    };
    let Some(kept) = photos.retain(db, g, p, data)? else {
        return Ok(false);
    };
    let after = quality(&kept);
    let text = photos.text(&kept)?;
    if before == (0, 0) && after.0 < 1000 {
        let changed=db.execute("UPDATE messages SET image_path=?,text=COALESCE(NULLIF(text,''),?) WHERE id=? AND image_path IS ?",params![kept.to_string_lossy(),text,id,previous])?;
        if changed > 0 {
            notice(
                db,
                g,
                "WARN",
                &format!("{g}：消息 {id} 的原图已失效，已保留原有识别文字及找回的小图"),
            )?;
        }
        return Ok(false);
    }
    let changed = db.execute(
        "UPDATE messages SET image_path=?,text=? WHERE id=? AND image_path IS ?",
        params![kept.to_string_lossy(), text, id, previous],
    )?;
    if changed > 0 {
        notice(
            db,
            g,
            "INFO",
            &format!(
                "{g}：照片换成更清楚的一份（{} px、{} KB → {} px、{} KB），重新识别",
                before.0,
                before.1 / 1024,
                after.0,
                after.1 / 1024
            ),
        )?;
    }
    Ok(changed > 0)
}
fn rows(db: &Connection, sql: &str, g: &str, since: &str) -> rusqlite::Result<Vec<Value>> {
    db.prepare(sql)?.query_map([g,since],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"fingerprint":r.get::<_,Option<String>>(1)?,"kind":"image","side":r.get::<_,String>(2)?,
        "sender":r.get::<_,Option<String>>(3)?,"tries":r.get::<_,i64>(4)?,"image_path":r.get::<_,Option<String>>(5)?,"upgraded":r.get::<_,bool>(6)?})))?.collect()
}
pub fn cached_pending(
    db: &mut Connection,
    g: &str,
    since: &str,
    data: &Path,
    thumbs: &Path,
    photos: &mut impl Photos,
) -> Result<Vec<Pending>> {
    let missing = rows(
        db,
        "SELECT m.id,m.fingerprint,m.side,m.sender,COALESCE(CAST(k.value AS INTEGER),0),NULL,0 FROM messages m JOIN questions q ON q.id=m.question_id LEFT JOIN kv k ON k.key='original_tries:'||m.id WHERE m.group_name=? AND m.kind='image' AND m.role IN ('student','context') AND m.image_path IS NULL AND m.seen_at>=? AND q.status IN ('COLLECTING','READY') AND COALESCE(CAST(k.value AS INTEGER),0)<2 ORDER BY m.id LIMIT 4",
        g,
        since,
    )?;
    let available = rows(
        db,
        "SELECT m.id,m.fingerprint,m.side,m.sender,0,m.image_path,COALESCE((SELECT CAST(value AS INTEGER) FROM kv WHERE kv.key='original_upgrade:'||m.id),0)>=3 FROM messages m JOIN questions q ON q.id=m.question_id WHERE m.group_name=? AND m.kind='image' AND m.role IN ('student','context') AND m.image_path IS NOT NULL AND m.seen_at>=? AND q.status IN ('COLLECTING','READY') ORDER BY 7,COALESCE((SELECT CAST(value AS INTEGER) FROM kv WHERE kv.key='original_upgrade:'||m.id),0),m.id",
        g,
        since,
    )?;
    let mut small = vec![];
    for r in available {
        let old = Path::new(r["image_path"].as_str().unwrap());
        let id = r["id"].as_i64().unwrap();
        if !old.starts_with(data) && old.is_file() {
            if let Some(kept) = photos.retain(db, g, old, data)? {
                if kept != old {
                    db.execute(
                        "UPDATE messages SET image_path=? WHERE id=? AND image_path=?",
                        params![kept.to_string_lossy(), id, old.to_string_lossy()],
                    )?;
                }
            }
        }
        if r["upgraded"] != true && small.len() < 4 && quality(old).0 < 1000 {
            small.push(r);
        }
    }
    let mut pending = vec![];
    for (upgrading, r) in small
        .into_iter()
        .map(|r| (true, r))
        .chain(missing.into_iter().map(|r| (false, r)))
    {
        let id = r["id"].as_i64().unwrap();
        let path = thumbs.join(format!("{id}.png"));
        if upgrading {
            // A small picture is looked for once. The bare tile of a page is tried three times:
            // the original may still be on its way.
            let key = format!("original_upgrade:{id}");
            let text: String = db.query_row(
                "SELECT COALESCE(text,'') FROM messages WHERE id=?",
                [id],
                |r| r.get(0),
            )?;
            let tries = if crate::originals::no_original(&json!({"text":text,"image_path":r["image_path"]})) {
                ledger::kv(db, &key)?.and_then(|v| v.as_i64()).unwrap_or_default() + 1
            } else {
                3
            };
            put(db, &key, &json!(tries))?;
            if !path.is_file() {
                continue;
            }
        }
        let thumb = if path.is_file() {
            Some(photos::load(&path).map_err(|e| error(&e.to_string()))?)
        } else {
            None
        };
        let candidate = thumb.as_ref().and_then(|im| photos.find(im));
        if upgrading {
            if upgrade(db, g, data, id, candidate.as_deref(), photos)? {
                continue;
            }
        } else if let Some(p) = candidate {
            save(db, g, data, id, &p, photos)?;
            continue;
        }
        pending.push(Pending {
            row: r,
            thumb,
            upgrading,
        });
    }
    Ok(pending)
}
pub fn fetch_originals(
    db: &mut Connection,
    d: &mut DesktopWindow,
    nav: &mut NativeNavigation,
    g: &str,
    data: &Path,
    thumbs: &Path,
) -> Result<()> {
    let since = (Local::now() - TimeDelta::hours(2)).to_rfc3339_opts(SecondsFormat::Secs, false);
    let mut pending = cached_pending(
        db,
        g,
        &since,
        data,
        thumbs,
        &mut LocalPhotos { nav, desktop: d },
    )?;
    if pending.is_empty() {
        return Ok(());
    }
    nav.select_group(d, g)?;
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    put(
        db,
        "activity:window",
        &json!({"what":format!("{g}：查找只有缩略图的照片，必要时往回翻聊天记录"),"group":g,"question_id":null,"since":epoch}),
    )?;
    let mut frame = nav.latest(d, g, false)?.0;
    let gap: Option<String> = db
        .query_row("SELECT last_error FROM groups WHERE name=?", [g], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let step = if gap.as_deref() == Some("补读未读数时两屏之间未能连上，保留读位并缩小步幅重试")
    {
        1
    } else {
        5
    };
    let mut paged = false;
    for index in 0..=8 {
        if index > 0 {
            paged = true;
            let Some(older) = nav.older(d, g, &mut frame, step)? else {
                break;
            };
            frame = older;
        }
        let mut shown = nav.messages(d, &frame, 0)?.messages;
        let mut remaining = vec![];
        let mut it = std::mem::take(&mut pending).into_iter().peekable();
        while let Some(p) = it.next() {
            let closest = shown
                .iter()
                .filter(|m| !m.cut && receipts::same(&m.record(), &p.row))
                .min_by_key(|m| {
                    hamming(
                        &m.fingerprint,
                        p.row["fingerprint"].as_str().unwrap_or_default(),
                    )
                });
            let Some(m) = closest else {
                remaining.push(p);
                continue;
            };
            let thumb = p
                .thumb
                .as_ref()
                .or(m.thumb.as_ref())
                .ok_or_else(|| error("照片缩略图不存在"))?;
            let path = download_photo(d, nav, &frame, m, thumb, data)?;
            frame = nav.capture(d, g)?;
            let id = p.row["id"].as_i64().unwrap();
            let tries = p.row["tries"].as_i64().unwrap_or_default() + 1;
            let mut port = LocalPhotos { nav, desktop: d };
            if p.upgrading {
                upgrade(db, g, data, id, path.as_deref(), &mut port)?;
            } else {
                if let Some(p) = path {
                    save(db, g, data, id, &p, &mut port)?;
                } else {
                    notice(
                        db,
                        g,
                        "WARN",
                        &format!("{g}：打开照片后仍没找到原图（第 {tries} 次）"),
                    )?;
                }
                put(db, &format!("original_tries:{id}"), &json!(tries))?;
            }
            if it.peek().is_some() || !remaining.is_empty() {
                shown = nav.messages(d, &frame, 0)?.messages;
            }
        }
        pending = remaining;
        if pending.is_empty() {
            break;
        }
    }
    if paged {
        nav.latest(d, g, false)?;
    }
    for p in pending {
        if !p.upgrading {
            let id = p.row["id"].as_i64().unwrap();
            let tries = p.row["tries"].as_i64().unwrap_or_default() + 1;
            put(db, &format!("original_tries:{id}"), &json!(tries))?;
            notice(
                db,
                g,
                "WARN",
                &format!("{g}：最近聊天记录中未定位到照片（第 {tries} 次）"),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cache(Option<PathBuf>, usize);
    impl Photos for Cache {
        fn find(&mut self, _: &RgbImage) -> Option<PathBuf> {
            self.1 += 1;
            self.0.clone()
        }
        fn retain(&mut self, _: &Connection, _: &str, p: &Path, _: &Path) -> Result<Option<PathBuf>> {
            Ok(Some(p.to_owned()))
        }
        fn text(&mut self, _: &Path) -> Result<String> {
            Ok("29. What is the text mainly about?".into())
        }
    }

    /// Ticket 903: one look for the original, then the page was answered from its tile.
    #[test]
    fn fs_read_166_the_original_behind_a_bare_tile_is_looked_for_three_times() {
        let dir = tempfile::tempdir().unwrap();
        let (data, thumbs) = (dir.path().join("data"), dir.path().join("thumbs"));
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&thumbs).unwrap();
        let file = |name: &str, w, h| {
            let path = data.join(name);
            RgbImage::new(w, h).save(&path).unwrap();
            path
        };
        let page = file("page.png", 1112, 1632);
        let run = |size: (u32, u32), text: &str, found_at: usize| {
            let mut store = crate::store::Store::open(Path::new(":memory:")).unwrap();
            let db = store.connection_mut();
            let seen = now();
            db.execute("INSERT INTO questions(id,group_name,student,created_at,status) VALUES(1,'合成群','甲',?,'READY')", [&seen]).unwrap();
            let tile = file("tile.png", size.0, size.1);
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,fingerprint,seen_at,image_path,text) VALUES(7,1,'合成群','甲','left','student','image','01',?,?,?)",
                params![seen, tile.to_string_lossy(), text]).unwrap();
            RgbImage::new(206, 301).save(thumbs.join("7.png")).unwrap();
            let mut photos = Cache(None, 0);
            for pass in 1..=5 {
                photos.0 = (pass >= found_at).then(|| page.clone());
                cached_pending(db, "合成群", "2000", &data, &thumbs, &mut photos).unwrap();
            }
            let path: String = db.query_row("SELECT image_path FROM messages WHERE id=7", [], |r| r.get(0)).unwrap();
            (photos.1, Path::new(&path) == page)
        };
        // Found on the third look; never found, it is not looked for without end.
        assert_eq!(run((197, 290), "", 3), (3, true));
        assert_eq!(run((197, 290), "", 9), (3, false));
        // A small picture with its words on it is looked for once, as before.
        assert_eq!(run((300, 60), "She has been looking forward to the trip.", 9), (1, false));
        assert_eq!(run((600, 800), "", 9), (1, false));

        // Four are looked for at a time, those not yet looked for first.
        let mut store = crate::store::Store::open(Path::new(":memory:")).unwrap();
        let db = store.connection_mut();
        let seen = now();
        db.execute("INSERT INTO questions(id,group_name,student,created_at,status) VALUES(1,'合成群','甲',?,'READY')", [&seen]).unwrap();
        let tile = file("tile.png", 197, 290);
        for id in 1..=5 {
            db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,fingerprint,seen_at,image_path,text) VALUES(?,1,'合成群','甲','left','student','image','01',?,?,'')",
                params![id, seen, tile.to_string_lossy()]).unwrap();
        }
        let mut photos = Cache(None, 0);
        for tried in [vec![1, 1, 1, 1], vec![2, 2, 2, 1, 1]] {
            cached_pending(db, "合成群", "2000", &data, &thumbs, &mut photos).unwrap();
            let counts: Vec<i64> = db.prepare("SELECT CAST(value AS INTEGER) FROM kv WHERE key GLOB 'original_upgrade:*' ORDER BY key").unwrap()
                .query_map([], |r| r.get(0)).unwrap().map(|n| n.unwrap()).collect();
            assert_eq!(counts, tried);
        }
    }
}
