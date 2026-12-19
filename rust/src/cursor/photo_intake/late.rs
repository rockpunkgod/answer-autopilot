//! A page answered without its original is explained by the program once the file turns up:
//! nobody has to look for it on the workbench (ticket 903).
use super::{Photos, Result, error, notice, put, quality};
use crate::{
    config::Settings,
    cursor::{delivery, ledger},
    duty,
    intake::{StudentMessage, record_part},
    overview::OPEN,
    store::rows,
};
use answer_vision::photos;
use chrono::{DateTime, Local, SecondsFormat, Utc};
use image::DynamicImage;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// How long after the explanation the original is still waited for, as for other make-ups.
const WAIT: i64 = 86_400;
/// A look through WeCom's cache is cheap, but the groups are read every few seconds.
const EVERY: i64 = 300;

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}

/// Photos of explained tickets that were known to lack something. Left alone: a ticket whose essay
/// is being checked again, one a teacher has added to or whose student a teacher has taken over,
/// and, for now, one whose student is being answered. A page the student photographed again is
/// left to the planning, which sees what has been explained since.
fn waiting(db: &Connection, g: &str, at: i64) -> rusqlite::Result<Vec<Value>> {
    rows(
        db,
        &format!(
            "SELECT m.id,m.question_id,m.text,m.image_path,m.kind,m.role,k.value AS rejected
             FROM messages m JOIN questions q ON q.id=m.question_id
             LEFT JOIN kv k ON k.key='unverified_original:'||m.id
             WHERE q.group_name=?1 AND q.status='SENT' AND unixepoch(q.sent_at) BETWEEN ?2-{WAIT} AND ?2
             AND COALESCE(q.answer,'') NOT LIKE '%【老师补充】%'
             AND m.kind='image' AND m.role IN ('student','context')
             AND EXISTS (SELECT 1 FROM kv WHERE key='incomplete:'||q.id)
             AND NOT EXISTS (SELECT 1 FROM kv WHERE key='late_original:'||m.id)
             AND NOT EXISTS (SELECT 1 FROM kv WHERE key='supplement_of:'||q.id)
             AND NOT EXISTS (SELECT 1 FROM kv WHERE key GLOB 'supplement_of:[0-9]*' AND value=CAST(q.id AS TEXT))
             AND NOT EXISTS (SELECT 1 FROM questions o WHERE o.group_name=q.group_name
                 AND o.student=q.student AND (o.status IN ({OPEN}) OR o.id>q.id AND o.status='HUMAN'))
             ORDER BY q.id,m.id"
        ),
        params![g, at],
    )
}

/// Where a file is already in hand.
#[derive(PartialEq)]
enum Known {
    No,
    /// Another photo of the ticket has it. That is either the same page sent twice, or this
    /// tile was taken for that page: the real one may still come.
    Here,
    /// Added on the workbench, or sent again by the student in a later ticket.
    Since,
}

fn received(db: &Connection, g: &str, id: i64, photo: i64, name: &str) -> Result<Known> {
    let imports = ledger::kv(db, &format!("cache_photo_imports:{id}"))?;
    let digest = name.split('.').next().unwrap_or_default();
    if imports.is_some_and(|v| v.get(digest).is_some()) {
        return Ok(Known::Since);
    }
    let same: Vec<_> = rows(
        db,
        "SELECT m.question_id,m.image_path FROM messages m JOIN questions o ON o.id=m.question_id
         WHERE o.group_name=?1 AND o.student=(SELECT student FROM questions WHERE id=?2)
         AND m.id<>?3 AND o.id>=?2 AND m.kind='image' AND m.image_path IS NOT NULL",
        params![g, id, photo],
    )?
    .into_iter()
    .filter(|m| file_name(text(m, "image_path")) == name)
    .collect();
    Ok(if same.iter().any(|m| m["question_id"] != id) {
        Known::Since
    } else if same.is_empty() {
        Known::No
    } else {
        Known::Here
    })
}

struct Page {
    photo: i64,
    ticket: i64,
    path: PathBuf,
    name: String,
    words: String,
    fingerprint: String,
    thumb: Vec<f32>,
    off: f32,
}

/// The page behind one tile, if its original is there by now.
fn look(
    db: &mut Connection,
    g: &str,
    data: &Path,
    thumbs: &Path,
    m: &Value,
    photos: &mut impl Photos,
) -> Result<Option<Page>> {
    let (Some(photo), Some(ticket)) = (m["id"].as_i64(), m["question_id"].as_i64()) else {
        return Ok(None);
    };
    let Ok(thumb) = photos::load(&thumbs.join(format!("{photo}.png"))) else {
        return Ok(None);
    };
    let Some(original) = photos.find(&thumb).filter(|p| quality(p).0 >= 1000) else {
        return Ok(None);
    };
    let Some(path) = photos.retain(db, g, &original, data)? else {
        return Ok(None);
    };
    let name = file_name(&path.to_string_lossy()).to_owned();
    // Two tiles unlike each other were given this very file before, and it was taken back.
    let rejected = serde_json::from_str::<String>(text(m, "rejected")).unwrap_or_default();
    if file_name(&rejected) == name {
        return Ok(None);
    }
    match received(db, g, ticket, photo, &name)? {
        Known::No => {}
        Known::Here => return Ok(None),
        Known::Since => {
            put(db, &format!("late_original:{photo}"), &Value::Bool(false))?;
            return Ok(None);
        }
    }
    let picture = match photos::load(&path) {
        Ok(picture) => picture,
        Err(e) => {
            put(db, &format!("late_original:{photo}"), &Value::Bool(false))?;
            return Err(error(&e.to_string()));
        }
    };
    // The search takes the nearest file there is, which while the page itself is missing can be
    // the page of another student. The small copy vouches for its original; without one the tile
    // has to show the page beyond doubt.
    let tile = photos::signature(&thumb, (80, 80));
    let off = photos::distance(&photos::signature(&picture, (80, 80)), &tile);
    let copied = !text(m, "image_path").is_empty();
    if off > if copied { 0.30 } else { 0.16 } {
        return Ok(None);
    }
    let words = photos.text(&path)?;
    if words.chars().filter(|c| c.is_alphanumeric()).count() < 20 {
        // Found, and there is no page on it.
        put(db, &format!("late_original:{photo}"), &Value::Bool(false))?;
        return Ok(None);
    }
    let small = DynamicImage::ImageRgb8(picture).thumbnail(256, 256).to_rgb8();
    let fingerprint = crate::cursor::chat::dhash(&small, 16);
    Ok(Some(Page { photo, ticket, path, name, words, fingerprint, thumb: tile, off }))
}

/// Returns the ticket made for the pages found, if any.
pub fn make_up(
    db: &mut Connection,
    st: &Settings,
    g: &str,
    data: &Path,
    thumbs: &Path,
    moment: DateTime<Utc>,
    photos: &mut impl Photos,
) -> Result<Option<i64>> {
    let at = moment.timestamp();
    let key = format!("late_original_scan:{g}");
    let group = rows(db, "SELECT name,enabled FROM groups WHERE name=?", [g])?.pop();
    if !duty::in_duty(st, moment)
        || !group.is_some_and(|group| duty::group_on(st, &group))
        || ledger::kv(db, &key)?
            .and_then(|v| v.as_i64())
            .is_some_and(|last| (0..EVERY).contains(&(at - last)))
    {
        return Ok(None);
    }
    put(db, &key, &json!(at))?;
    let mut found: Vec<Page> = vec![];
    for m in waiting(db, g, at)? {
        // One ticket at a time: the next one waits for the next look.
        if found.first().is_some_and(|p| m["question_id"] != p.ticket)
            || !crate::originals::no_original(&m)
        {
            continue;
        }
        match look(db, g, data, thumbs, &m, photos) {
            Ok(page) => found.extend(page),
            // One bad file must not keep the others waiting.
            Err(e) => notice(
                db,
                g,
                "WARN",
                &format!("{g}：消息 {} 找回的原图读不出来，其余照片照常（{e}）", m["id"]),
            )?,
        }
    }
    let Some(id) = found.first().map(|p| p.ticket) else {
        return Ok(None);
    };
    // One file for two tiles: the same page sent twice, or the nearer of the two.
    found.sort_by(|a, b| a.off.total_cmp(&b.off));
    let mut pages: Vec<Page> = vec![];
    let mut twice = vec![];
    for page in found {
        match pages.iter().find(|p| p.name == page.name) {
            None => pages.push(page),
            Some(p) if photos::distance(&p.thumb, &page.thumb) <= 0.14 => twice.push(page.photo),
            Some(_) => {}
        }
    }
    pages.sort_by_key(|p| p.photo);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Reading the pages takes a while: the student may have written again in the meantime.
    let still = waiting(&tx, g, at)?;
    let mut kept = vec![];
    for page in pages {
        if still.iter().any(|m| m["id"] == page.photo)
            && received(&tx, g, id, page.photo, &page.name)? == Known::No
        {
            kept.push(page);
        }
    }
    let Some(q) = rows(&tx, "SELECT * FROM questions WHERE id=?", [id])?.pop() else {
        return Ok(None);
    };
    if kept.is_empty() {
        return Ok(None);
    }
    for photo in kept.iter().map(|p| p.photo).chain(twice) {
        ledger::put(&tx, &format!("late_original:{photo}"), &Value::Bool(true))?;
    }
    let stamp = moment
        .with_timezone(&Local)
        .to_rfc3339_opts(SecondsFormat::Secs, false);
    let context = json!({"scope":"specific","photo_makeup_of":id,"source_question_ids":[id],"late_original":true});
    let child = crate::worker::makeup::create(&tx, &q, &context, moment)?;
    // A passage can run on from a page that was read. The program lays the other pages beside
    // this one, as a teacher would. An essay is corrected from its own pages: with the others
    // there, one already corrected would be taken up again.
    let pages = if crate::planning::is_writing(text(&q, "kind")) {
        vec![]
    } else {
        rows(
            &tx,
            "SELECT id,kind,role,text,image_path FROM messages WHERE question_id=? AND role='student' AND kind='image' ORDER BY id",
            [id],
        )?
        .into_iter()
        .filter(|m| !crate::originals::no_original(m) && kept.iter().all(|p| m["id"] != p.photo))
        .map(|m| m["id"].clone())
        .collect()
    };
    let sources = format!("photo_sources:{child}");
    let mut record = ledger::kv(&tx, &sources)?.unwrap_or_else(|| json!({}));
    record["images"] = pages.into();
    record["late_original"] = true.into();
    ledger::put(&tx, &sources, &record)?;
    let imports = format!("cache_photo_imports:{id}");
    let mut imported: BTreeMap<String, Value> = ledger::kv(&tx, &imports)?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    for page in &kept {
        let path = page.path.to_string_lossy();
        let part = StudentMessage {
            group: g,
            sender: text(&q, "student"),
            kind: "image",
            text: &page.words,
            image_path: Some(&path),
            fingerprint: &page.fingerprint,
            quoted_json: None,
        };
        let new = record_part(&tx, &part, child, &stamp)?;
        ledger::put(&tx, &format!("cache_photo_part:{new}"), &Value::Bool(true))?;
        let digest = page.name.split('.').next().unwrap_or_default();
        imported.insert(digest.to_owned(), json!(child));
    }
    ledger::put(&tx, &imports, &json!(imported))?;
    let note = format!(
        "找到第 {id} 单当时只有缩略图的 {} 张原图，新建第 {child} 单自动补讲",
        kept.len()
    );
    for n in [id, child] {
        delivery::event(&tx, &stamp, "INFO", &note, &json!({"id":n,"group_name":g}))?;
    }
    tx.commit()?;
    Ok(Some(child))
}

/// The same at the end of a reading pass, which it must not fail.
pub fn after_reading(
    db: &mut Connection,
    st: &Settings,
    g: &str,
    thumbs: &Path,
    photos: &mut impl Photos,
) -> Result<()> {
    if let Err(e) = make_up(db, st, g, &st.home, thumbs, Utc::now(), photos) {
        notice(db, g, "WARN", &format!("{g}：补讲找回原图的照片时出错，稍后再试（{e}）"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use image::{Rgb, RgbImage};

    const PAGE: &str = "29. What is the text mainly about? A. Winter camps. B. Summer jobs.";

    /// The same picture in any size; another `seed` is another page.
    fn sheet(seed: u32, w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let cell = (x * 12 / w + y * 18 / h * 12 + seed * 977).wrapping_mul(2_654_435_761);
            Rgb([if cell >> 30 == 0 { 60 } else { 220 }; 3])
        })
    }

    struct Cache {
        original: Option<PathBuf>,
        words: &'static str,
        looked: usize,
    }
    impl Photos for Cache {
        fn find(&mut self, _: &RgbImage) -> Option<PathBuf> {
            self.looked += 1;
            self.original.clone()
        }
        fn retain(
            &mut self,
            _: &Connection,
            _: &str,
            p: &Path,
            data: &Path,
        ) -> Result<Option<PathBuf>> {
            Ok(Some(crate::originals::retain_original(p, data).unwrap()))
        }
        fn text(&mut self, _: &Path) -> Result<String> {
            Ok(self.words.into())
        }
    }

    struct Case {
        dir: tempfile::TempDir,
        store: Store,
        st: Settings,
        photos: Cache,
        now: DateTime<Utc>,
    }
    /// Ticket 1 was sent an hour ago with a question left open on photo 7, of which only the
    /// chat's tile was found.
    fn case() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        std::fs::create_dir_all(path("thumbs")).unwrap();
        sheet(1, 206, 301).save(path("thumbs/7.png")).unwrap();
        sheet(1, 197, 290).save(path("tile.png")).unwrap();
        sheet(1, 1112, 1632).save(path("page.png")).unwrap();
        sheet(2, 1112, 1632).save(path("other.png")).unwrap();
        let mut st = Settings::load(dir.path());
        st.values["test_mode"] = true.into();
        st.values["test_group"] = "合成群".into();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let now = Utc::now();
        let sent = (now - chrono::TimeDelta::hours(1)).to_rfc3339();
        let asked = (now - chrono::TimeDelta::hours(2)).to_rfc3339();
        let db = store.connection();
        db.execute("INSERT INTO groups(name,enabled) VALUES('合成群',1)", []).unwrap();
        db.execute("INSERT INTO questions(id,group_name,student,created_at,sent_at,ack_at,status) VALUES(1,'合成群','甲',?1,?2,5,'SENT')", [&asked, &sent]).unwrap();
        db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text) VALUES(6,1,'合成群','甲','left','student','text',?,'C篇29题讲一下')", [&asked]).unwrap();
        db.execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) VALUES(7,1,'合成群','甲','left','student','image',?,'',?)",
            params![asked, path("tile.png").to_string_lossy()]).unwrap();
        store.put("incomplete:1", &json!({"gaps":["待定"]})).unwrap();
        let photos = Cache {
            original: Some(path("page.png")),
            words: PAGE,
            looked: 0,
        };
        Case { dir, store, st, photos, now }
    }
    impl Case {
        fn run(&mut self) -> Option<i64> {
            let data = self.dir.path();
            make_up(
                self.store.connection_mut(),
                &self.st,
                "合成群",
                data,
                &data.join("thumbs"),
                self.now,
                &mut self.photos,
            )
            .unwrap()
        }
        fn later(&mut self, seconds: i64) -> Option<i64> {
            self.now += chrono::TimeDelta::seconds(seconds);
            self.run()
        }
        fn sql(&self, sql: &str) {
            self.store.connection().execute(sql, []).unwrap();
        }
    }

    #[test]
    fn fs_ticket_122_a_page_found_after_the_explanation_is_made_up_without_anyone() {
        // Not there yet; looked for again after a while, and then explained in its own ticket.
        let mut c = case();
        let original = c.photos.original.take();
        assert_eq!((c.run(), c.photos.looked), (None, 1));
        c.photos.original = original;
        assert_eq!((c.later(60), c.photos.looked), (None, 1));
        let child = c.later(EVERY).unwrap();
        let db = c.store.connection();
        let row = rows(db, "SELECT * FROM questions WHERE id=?", [child]).unwrap().remove(0);
        // No second 收到, and the deadline counts from now.
        assert_eq!((&row["status"], &row["ack_state"], &row["ack_at"]), (&json!("READY"), &json!("SENT"), &json!(5.0)));
        let context: Value = serde_json::from_str(text(&row, "context_plan")).unwrap();
        assert_eq!(context, json!({"scope":"specific","photo_makeup_of":1,"source_question_ids":[1],"late_original":true}));
        let parts = rows(db, "SELECT * FROM messages WHERE question_id=?", [child]).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!((text(&parts[0], "text"), quality(Path::new(text(&parts[0], "image_path"))).0), (PAGE, 1632));
        assert_eq!(c.store.get(&format!("cache_photo_part:{}", parts[0]["id"])).unwrap(), Some(json!(true)));
        let sources = c.store.get(&format!("photo_sources:{child}")).unwrap().unwrap();
        assert_eq!((&sources["words"], &sources["images"], &sources["late_original"]), (&json!([6]), &json!([]), &json!(true)));
        // Once only, also after the new ticket is through.
        c.sql("UPDATE questions SET status='SENT',sent_at=datetime('now')");
        assert_eq!(c.later(EVERY), None);
        assert_eq!(c.photos.looked, 2);
    }

    #[test]
    fn fs_ticket_122_nothing_is_made_up_that_is_not_missing() {
        let path = |c: &Case, name: &str| c.dir.path().join(name).to_string_lossy().into_owned();
        // Each of these leaves the ticket alone.
        let cases: [(&str, fn(&mut Case)); 14] = [
            ("nothing was left open", |c| c.sql("DELETE FROM kv WHERE key='incomplete:1'")),
            ("explained two days ago", |c| c.now += chrono::TimeDelta::days(2)),
            ("not explained yet", |c| c.sql("UPDATE questions SET status='SENDING'")),
            ("taken over by a teacher", |c| c.sql("UPDATE questions SET status='HUMAN'")),
            ("the essay is being checked again", |c| c.sql("INSERT INTO kv VALUES('supplement_of:2','1')")),
            ("a teacher added to the explanation", |c| c.sql("UPDATE questions SET answer='讲解\n【老师补充】29 题选 B'")),
            ("a teacher answers the student now", |c| c.sql("INSERT INTO questions(id,group_name,student,created_at,status) VALUES(2,'合成群','甲','2026-01-15T09:00:00+09:00','HUMAN')")),
            ("the nearest file is another page", |c| c.photos.original = Some(c.dir.path().join("other.png"))),
            ("the picture came in a forwarded record", |c| c.sql("UPDATE messages SET role='record' WHERE id=7")),
            ("this very file was taken back before", |c| {
                let kept = crate::originals::retain_original(&c.dir.path().join("page.png"), c.dir.path()).unwrap();
                c.store.put("unverified_original:7", &json!(kept.to_string_lossy())).unwrap();
                c.sql("UPDATE messages SET image_path=NULL,text='这几张照片的原图没取到' WHERE id=7");
            }),
            ("the student is being answered again", |c| c.sql("INSERT INTO questions(id,group_name,student,created_at,status) VALUES(2,'合成群','甲','2026-01-15T09:00:00+09:00','ANSWERING')")),
            ("the photo was read", |c| c.sql("UPDATE messages SET text='29. What is the text mainly about?' WHERE id=7")),
            ("not this group's turn", |c| c.st.values["test_group"] = "另一个群".into()),
            ("only another small copy", |c| c.photos.original = Some(c.dir.path().join("tile.png"))),
        ];
        for (why, change) in cases {
            let mut c = case();
            change(&mut c);
            assert_eq!(c.run(), None, "{why}");
        }
        // Found, with no page on it: not looked for again.
        let mut c = case();
        c.photos.words = "A+";
        assert_eq!((c.run(), c.later(EVERY), c.photos.looked), (None, None, 1));
        // The student sent the same file again and was answered from it.
        let mut c = case();
        let kept = crate::originals::retain_original(Path::new(&path(&c, "page.png")), c.dir.path()).unwrap();
        c.sql("INSERT INTO questions(id,group_name,student,created_at,status) VALUES(2,'合成群','甲','2026-01-15T09:00:00+09:00','SENT')");
        c.store.connection().execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) VALUES(8,2,'合成群','甲','left','student','image','2026-01-15T09:00:00+09:00',?,?)",
            params![PAGE, kept.to_string_lossy()]).unwrap();
        assert_eq!((c.run(), c.later(EVERY), c.photos.looked), (None, None, 1));
        // The tile was taken for another page of the ticket, whose file is in hand. The page
        // itself comes later. So it does after a file that was taken back.
        for taken_back in [false, true] {
            let mut c = case();
            let wrong = crate::originals::retain_original(&c.dir.path().join("page.png"), c.dir.path()).unwrap();
            let wrong = wrong.to_string_lossy().into_owned();
            if taken_back {
                c.store.put("unverified_original:7", &json!(wrong)).unwrap();
            } else {
                c.store.connection().execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) VALUES(8,1,'合成群','甲','left','student','image','2026-01-15T09:00:00+09:00',?,?)",
                    params![PAGE, wrong]).unwrap();
            }
            assert_eq!(c.run(), None);
            // The same page saved again, with other bytes.
            sheet(1, 1111, 1632).save(c.dir.path().join("real.png")).unwrap();
            c.photos.original = Some(c.dir.path().join("real.png"));
            assert!(c.later(EVERY).is_some());
        }
        // Someone already added it on the workbench.
        let mut c = case();
        let digest = kept.file_stem().unwrap().to_string_lossy().into_owned();
        c.store.put("cache_photo_imports:1", &json!({digest:9})).unwrap();
        assert_eq!(c.run(), None);
    }

    /// Two pages of one ticket go into one new ticket; the same file behind two tiles once.
    #[test]
    fn fs_ticket_122_the_pages_of_one_ticket_are_made_up_together() {
        let mut c = case();
        let tile = c.dir.path().join("tile.png");
        sheet(1, 206, 300).save(c.dir.path().join("thumbs/8.png")).unwrap();
        c.store.connection().execute("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) VALUES(8,1,'合成群','甲','left','student','image','2026-01-15T09:00:00+09:00','',?)",
            [tile.to_string_lossy()]).unwrap();
        let child = c.run().unwrap();
        let count: i64 = c.store.connection().query_row("SELECT count(*) FROM messages WHERE question_id=?", [child], |r| r.get(0)).unwrap();
        assert_eq!((count, c.photos.looked), (1, 2));
    }

    /// A quarter of WeCom's files are PNG under the name .jpg, and some have no extension. One
    /// that cannot be read at all does not keep the next ticket waiting.
    #[test]
    fn fs_ticket_122_files_are_read_by_content_and_one_at_a_time() {
        for name in ["page.jpg", "page"] {
            let mut c = case();
            let file = c.dir.path().join(name);
            std::fs::copy(c.dir.path().join("page.png"), &file).unwrap();
            c.photos.original = Some(file);
            assert!(c.run().is_some(), "{name}");
        }
        struct Torn(Cache);
        impl Photos for Torn {
            fn find(&mut self, thumb: &RgbImage) -> Option<PathBuf> {
                self.0.find(thumb)
            }
            fn retain(&mut self, db: &Connection, g: &str, p: &Path, data: &Path) -> Result<Option<PathBuf>> {
                self.0.retain(db, g, p, data)
            }
            fn text(&mut self, p: &Path) -> Result<String> {
                if self.0.looked == 1 {
                    return Err(error("合成识别错误"));
                }
                self.0.text(p)
            }
        }
        let mut c = case();
        c.sql("INSERT INTO questions(id,group_name,student,created_at,sent_at,ack_at,status) SELECT 2,group_name,'乙',created_at,sent_at,ack_at,status FROM questions");
        c.sql("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) SELECT 9,2,group_name,'乙',side,role,kind,seen_at,text,image_path FROM messages WHERE id=7");
        c.sql("INSERT INTO kv VALUES('incomplete:2','{}')");
        sheet(1, 206, 301).save(c.dir.path().join("thumbs/9.png")).unwrap();
        let (data, thumbs) = (c.dir.path().to_owned(), c.dir.path().join("thumbs"));
        let mut torn = Torn(c.photos);
        let child = make_up(c.store.connection_mut(), &c.st, "合成群", &data, &thumbs, c.now, &mut torn).unwrap().unwrap();
        let student: String = c.store.connection().query_row("SELECT student FROM questions WHERE id=?", [child], |r| r.get(0)).unwrap();
        let warned: i64 = c.store.connection().query_row("SELECT count(*) FROM events WHERE level='WARN'", [], |r| r.get(0)).unwrap();
        assert_eq!((student.as_str(), warned), ("乙", 1));
    }

    /// The planning of the new ticket sees what went out before it, and keeps knowing that the
    /// page was found by the program after the plan is made again.
    #[test]
    fn fs_ticket_124_a_make_up_knows_what_was_explained_and_keeps_to_itself() {
        let mut c = case();
        c.sql("UPDATE questions SET answer='23 题讲解',summary='23 A\n29 待定',kind='阅读理解',targets='23,29',plan='[]'");
        c.sql("INSERT INTO questions(id,group_name,student,created_at,sent_at,ack_at,status,answer,summary) SELECT 2,group_name,student,created_at,sent_at,ack_at,status,'29 题讲解','29 B' FROM questions");
        c.sql("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text) SELECT 9,2,group_name,sender,side,role,kind,seen_at,'29题呢' FROM messages WHERE id=6");
        // Photo 5 was read and explained; its passage may run on to the page that was not.
        c.sql("INSERT INTO messages(id,question_id,group_name,sender,side,role,kind,seen_at,text,image_path) SELECT 5,1,group_name,sender,side,role,kind,seen_at,'C. A prehistoric sea cow was eaten by a shark and a crocodile.','gone.jpg' FROM messages WHERE id=7");
        let child = c.run().unwrap();
        c.sql("UPDATE questions SET context_plan=NULL WHERE status='READY'");
        let row = rows(c.store.connection(), "SELECT * FROM questions WHERE id=?", [child]).unwrap().remove(0);
        let seen = crate::question_context::before_photo_reviews(&c.store, &row, "老师", 1500).unwrap();
        let told = |id: i64| {
            let turn = seen.history.iter().find(|h| h["id"] == id).unwrap();
            (text(turn, "summary").to_owned(), text(turn, "answer").to_owned())
        };
        assert_eq!(told(1), ("23 A\n29 待定".into(), "23 题讲解".into()));
        assert_eq!(told(2), ("29 B".into(), "29 题讲解".into()));
        assert_eq!((&seen.plan["cache_photo_makeup"], &seen.plan["late_original"]), (&json!(true), &json!(true)));
        // The page already read is there to look at, and the note says which one is new.
        let pages: Vec<_> = seen.catalog.iter().map(|p| (p["question_id"].as_i64().unwrap(), p["image_number"].as_i64().unwrap())).collect();
        assert_eq!(pages, [(1, 1), (child, 2)]);
        let q = json!({"id":child,"context_plan":seen.plan,"image_catalog":seen.catalog,"history":seen.history});
        let note = crate::materials::cache_makeup_note(&q).unwrap();
        assert!(note.contains("图片 2 是原单里的一张") && note.contains("图片 1 ") && note.contains("C篇29题讲一下"), "{note}");

        // What the student writes in the meantime is a question of its own, with its own 收到.
        let at = (c.now + chrono::TimeDelta::seconds(5)).to_rfc3339();
        let next = crate::intake::record_student(
            c.store.connection_mut(),
            &StudentMessage { group: "合成群", sender: "甲", kind: "text", text: "那 30 题为什么不选 C", image_path: None, fingerprint: "0f", quoted_json: None },
            true, (c.now.timestamp() + 5) as f64, &at,
        ).unwrap();
        assert_ne!(next.0, child);
        let ack: String = c.store.connection().query_row("SELECT ack_state FROM questions WHERE id=?", [next.0], |r| r.get(0)).unwrap();
        assert_eq!(ack, "PENDING");
        // Also while the make-up is being sent with something still open in it.
        c.sql(&format!("UPDATE questions SET status='SENDING' WHERE id={child}"));
        c.sql(&format!("UPDATE questions SET status='SENT',sent_at=datetime('now') WHERE id={}", next.0));
        c.store.put(&format!("incomplete:{child}"), &json!({"gaps":["待定"]})).unwrap();
        let third = crate::intake::record_student(
            c.store.connection_mut(),
            &StudentMessage { group: "合成群", sender: "甲", kind: "text", text: "23 题为什么不选 B", image_path: None, fingerprint: "1f", quoted_json: None },
            true, (c.now.timestamp() + 9) as f64, &at,
        ).unwrap();
        assert!(third.0 != child && third.0 != next.0);
        assert_eq!(c.store.get(&format!("interrupt:{child}")).unwrap(), None);
        // The make-up goes out while that question waits: its answer has to know.
        let sent = (c.now + chrono::TimeDelta::minutes(10)).to_rfc3339();
        c.sql(&format!("UPDATE questions SET status='SENT',sent_at='{sent}',answer='29 题补讲',summary='29 B' WHERE id={child}"));
        let row = rows(c.store.connection(), "SELECT * FROM questions WHERE id=?", [next.0]).unwrap().remove(0);
        let seen = crate::question_context::before_photo_reviews(&c.store, &row, "老师", 1500).unwrap();
        let turn = seen.history.iter().find(|h| h["id"] == child).unwrap();
        assert_eq!((text(turn, "summary"), text(turn, "answer")), ("29 B", "29 题补讲"));
    }
}
