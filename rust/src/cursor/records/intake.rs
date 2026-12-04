use super::{Entry, Result, err};
use crate::cursor::photo_intake::{persist_png, retain_photo};
use crate::cursor::{
    chat, delivery, desktop::DesktopWindow, fingerprint::text_key, ledger,
    navigation::NativeNavigation,
};
use chrono::{Local, SecondsFormat, TimeDelta};
use image::RgbImage;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn now() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}
fn epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub struct Card {
    pub id: i64,
    pub fingerprint: String,
    pub text: String,
    pub sender: String,
    pub question: i64,
    pub wait_until: i64,
}
pub fn pending_cards(db: &Connection, g: &str, since: &str) -> rusqlite::Result<Vec<Card>> {
    let mut stmt=db.prepare("SELECT m.id,m.fingerprint,m.text,m.sender,m.question_id,CAST(strftime('%s',m.seen_at) AS INTEGER)+600 FROM messages m JOIN questions q ON q.id=m.question_id WHERE m.group_name=? AND m.kind='record' AND m.role='student' AND m.seen_at>=? AND NOT EXISTS (SELECT 1 FROM kv WHERE key='record_done:'||m.id) AND COALESCE((SELECT CAST(value AS INTEGER) FROM kv WHERE key='record_tries:'||m.id),0)<2 AND q.status IN ('COLLECTING','READY') ORDER BY m.id")?;
    stmt.query_map([g, since], |r| {
        Ok(Card {
            id: r.get(0)?,
            fingerprint: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            text: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            sender: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            question: r.get(4)?,
            wait_until: r.get::<_, Option<i64>>(5)?.unwrap_or_default(),
        })
    })?
    .collect()
}
struct Material<'a> {
    kind: &'static str,
    key: String,
    text: String,
    path: Option<String>,
    thumb: Option<&'a RgbImage>,
}
pub trait RecordMaterial {
    fn image(&mut self, db: &Connection, group: &str, crop: &RgbImage)
    -> Result<(PathBuf, String)>;
    fn thumbnail(&mut self, id: i64, crop: &RgbImage) -> Result<()>;
}
pub struct LocalMaterial<'a> {
    pub navigation: &'a NativeNavigation,
    pub desktop: &'a DesktopWindow,
    pub data_dir: &'a Path,
    pub thumbs_dir: &'a Path,
}
impl RecordMaterial for LocalMaterial<'_> {
    fn image(&mut self, db: &Connection, g: &str, crop: &RgbImage) -> Result<(PathBuf, String)> {
        let dir = self.data_dir.join("record-images");
        std::fs::create_dir_all(&dir).map_err(|e| err(&e.to_string()))?;
        let origin = self.navigation.matcher.find_original(
            crop,
            &self.navigation.cache_root,
            Local::now(),
            self.navigation.lookback_hours,
        );
        let retained = match origin {
            Some(source) => retain_photo(db, g, &source, self.data_dir)?,
            None => None,
        };
        let path = match retained {
            Some(path) => path,
            None => persist_png(crop, &dir)?,
        };
        let mut ocr = self
            .desktop
            .ocr
            .lock()
            .map_err(|_| err("本地识图线程已退出"))?;
        let text = answer_vision::paper::original_text(&mut ocr, &path)
            .map_err(|e| err(&e.to_string()))?;
        Ok((path, text))
    }
    fn thumbnail(&mut self, id: i64, crop: &RgbImage) -> Result<()> {
        answer_vision::photos::thumbnail(crop, 300)
            .save(self.thumbs_dir.join(format!("{id}.png")))
            .map_err(|e| err(&e.to_string()))
    }
}
pub fn store_record(
    db: &mut Connection,
    g: &str,
    card: &Card,
    entries: &[Entry],
    material: &mut impl RecordMaterial,
    at: &str,
    moment: f64,
) -> Result<()> {
    let mut prepared = vec![];
    let mut lines = vec![];
    for e in entries {
        if let Some(im) = &e.crop {
            let (path, text) = material.image(db, g, im)?;
            prepared.push(Material {
                kind: "image",
                key: chat::dhash(im, 16),
                text,
                path: Some(path.to_string_lossy().into_owned()),
                thumb: Some(im),
            });
            lines.push(format!("{} {}：[图片]", e.sender, e.when));
        } else {
            prepared.push(Material {
                kind: "text",
                key: text_key(&e.text),
                text: format!("（聊天记录里 {} {} 说）{}", e.sender, e.when, e.text),
                path: None,
                thumb: None,
            });
            lines.push(format!(
                "{} {}：{}",
                e.sender,
                e.when,
                e.text.chars().take(200).collect::<String>()
            ));
        }
    }
    let transcript = format!(
        "【学生转发了一段聊天记录：{}，共 {} 条】\n{}",
        card.text.split('\n').next().unwrap_or_default(),
        entries.len(),
        lines.join("\n")
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let question:Option<(String,String)>=tx.query_row("SELECT q.status,q.student FROM questions q JOIN messages m ON m.question_id=q.id WHERE q.id=? AND m.id=? AND m.group_name=? AND m.sender=? AND m.kind='record' AND m.role='student' AND q.status IN ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED')",params![card.question,card.id,g,card.sender],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let done = format!("record_done:{}", card.id);
    let Some((status, student)) = question else {
        return Ok(());
    };
    if ledger::kv(&tx, &done)?
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        > 0
    {
        return Ok(());
    }
    let mut thumbs = vec![];
    for m in prepared {
        tx.execute("INSERT INTO messages(group_name,side,sender,kind,fingerprint,text,image_path,role,question_id,seen_at) VALUES(?,'left',?,?,?,?,?,'record',?,?)",
            params![g,card.sender,m.kind,m.key,m.text,m.path,card.question,at])?;
        if let Some(im) = m.thumb {
            thumbs.push((tx.last_insert_rowid(), im));
        }
    }
    tx.execute(
        "UPDATE messages SET text=? WHERE id=?",
        params![transcript, card.id],
    )?;
    ledger::put(&tx, &done, &json!(entries.len()))?;
    let related = json!({"id":card.question,"group_name":g});
    if status != "COLLECTING" {
        tx.execute("UPDATE questions SET status='COLLECTING',kind=NULL,targets=NULL,reason=NULL,answer=NULL,plan=NULL,summary=NULL,check_note=NULL,search_result=NULL,intent_result=NULL,context_plan=NULL,sent_segments=0,context_searched=0,attempts=0,next_try_at=0,last_error=NULL WHERE id=?",[card.question])?;
        delivery::event(
            &tx,
            at,
            "INFO",
            &format!("{g}：{student} 又补充了消息，并进同一道题重新作答"),
            &related,
        )?;
    }
    tx.execute(
        "UPDATE questions SET updated_at=?,next_try_at=0 WHERE id=?",
        params![moment, card.question],
    )?;
    tx.commit()?;
    let count = thumbs.len();
    for (id, image) in thumbs {
        if let Err(e) = material.thumbnail(id, image) {
            eprintln!("转发图片缩略图未保存（{e}）");
        }
    }
    delivery::event(
        db,
        at,
        "INFO",
        &format!(
            "{g}：读完 {} 转发的聊天记录：{} 条（{count} 张图片），并进同一道题",
            card.sender,
            entries.len()
        ),
        &related,
    )
}
pub fn open_records(
    db: &mut Connection,
    d: &mut DesktopWindow,
    nav: &mut NativeNavigation,
    g: &str,
    data: &Path,
    thumbs: &Path,
    stop: &AtomicBool,
) -> Result<()> {
    let since = (Local::now() - TimeDelta::hours(2)).to_rfc3339_opts(SecondsFormat::Secs, false);
    let rows = pending_cards(db, g, &since)?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut frame = match nav.capture(d, g) {
        Ok(f) => f,
        Err(e) if e.to_string().starts_with("GROUP_CHANGED_WHILE_READING") => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut shown = frame.plain_messages(d)?.messages.clone();
    let mut opened = 0;
    for (index, row) in rows.iter().enumerate() {
        let cards = shown
            .iter()
            .filter(|m| {
                m.kind == "record"
                    && !m.cut
                    && m.side == "left"
                    && m.fingerprint == row.fingerprint
                    && !m.sender_cut
                    && m.sender == row.sender
            })
            .collect::<Vec<_>>();
        if cards.len() != 1 {
            if row.wait_until as f64 > epoch() {
                db.execute(
                    "UPDATE questions SET next_try_at=MAX(next_try_at,?) WHERE id=?",
                    params![row.wait_until, row.question],
                )?;
            }
            continue;
        }
        let key = format!("record_tries:{}", row.id);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tries = ledger::kv(&tx, &key)?.and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        if tries > 2 || ledger::kv(&tx, &format!("record_done:{}", row.id))?.is_some() {
            continue;
        }
        tx.execute(
            "UPDATE questions SET next_try_at=MAX(next_try_at,?) WHERE id=?",
            params![epoch() + 600., row.question],
        )?;
        ledger::put(&tx, &key, &json!(tries))?;
        ledger::put(
            &tx,
            "activity:window",
            &json!({"what":format!("{g}：打开 {} 转发的聊天记录，逐条读取",row.sender),"group":g,"question_id":row.question,"since":epoch()}),
        )?;
        tx.commit()?;
        opened += 1;
        let result = super::window::read_record(
            db,
            d,
            &frame,
            cards[0],
            if tries == 1 { 3 } else { 1 },
            stop,
            &mut || {
                if let Some(f) = nav.heartbeat.as_mut() {
                    f();
                }
            },
            g,
            data,
        );
        let tag = json!({"id":row.question,"group_name":g});
        match result {
            Ok(entries) if !entries.is_empty() => {
                let mut local = LocalMaterial {
                    navigation: nav,
                    desktop: d,
                    data_dir: data,
                    thumbs_dir: thumbs,
                };
                store_record(db, g, row, &entries, &mut local, &now(), epoch())?;
            }
            outcome => {
                let body = match outcome {
                    Err(e) => format!("{g}：读取转发的聊天记录失败（第 {tries} 次）：{e}"),
                    _ => format!("{g}：聊天记录窗口里没读出内容（第 {tries} 次）"),
                };
                delivery::event(db, &now(), "WARN", &body, &tag)?;
                if tries >= 2 {
                    db.execute(
                        "UPDATE questions SET next_try_at=0 WHERE id=?",
                        [row.question],
                    )?;
                    delivery::event(
                        db,
                        &now(),
                        "WARN",
                        &format!(
                            "{g}：两次都没读出 {} 转发的聊天记录，按卡片预览继续",
                            row.sender
                        ),
                        &tag,
                    )?;
                }
            }
        }
        frame = nav.latest(d, g, false)?.0;
        if opened == 3 || index + 1 == rows.len() {
            break;
        }
        shown = frame.plain_messages(d)?.messages.clone();
    }
    Ok(())
}
