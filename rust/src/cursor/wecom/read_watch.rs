//! Limit cancellation to the automated read job. The phone, delivery
//! ledger and standalone viewer have separate ownership protocols.
use super::{Result, Window};
use crate::{config::truthy, cursor::ledger, workbench_router::performance};
use rusqlite::Connection;
#[cfg(feature = "native-ocr")]
use std::path::Path;

pub(super) struct ReadWatch {
    db: Connection,
    generation: Option<String>,
}

impl ReadWatch {
    #[cfg(feature = "native-ocr")]
    fn new(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let generation = ledger::kv(&db, performance::EPOCH)?.map(|v| v.to_string());
        Ok(Self { db, generation })
    }

    fn interrupted(&self) -> rusqlite::Result<bool> {
        // Check all three values in the same WAL snapshot without holding
        // a transaction over OCR, scrolling or a window message.
        let mut stmt = self.db.prepare_cached(
            "SELECT (SELECT value FROM kv WHERE key=?1),
                    (SELECT value FROM kv WHERE key='paused'),
                    (SELECT value FROM kv WHERE key='remote:takeover')",
        )?;
        stmt.query_row([performance::EPOCH], |r| {
            if r.get::<_, Option<String>>(0)? != self.generation {
                return Ok(true);
            }
            for i in [1, 2] {
                if let Some(raw) = r.get::<_, Option<String>>(i)?
                    && truthy(&ledger::decode(&raw)?)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }
}

impl Window {
    #[cfg(feature = "native-ocr")]
    pub(crate) fn begin_read_watch(&mut self, path: Option<&Path>) -> rusqlite::Result<()> {
        self.read_watch = path.map(ReadWatch::new).transpose()?;
        Ok(())
    }

    #[cfg(feature = "native-ocr")]
    pub(crate) fn end_read_watch(&mut self) -> rusqlite::Result<bool> {
        match self.read_watch.take() {
            Some(watch) => watch.interrupted(),
            None => Ok(false),
        }
    }

    // Once a material transaction starts, finish it before announcing a
    // handoff. In particular, a half-open record must not spend its retry.
    #[cfg(feature = "native-ocr")]
    pub(crate) fn finish_navigation(&mut self) -> Result<()> {
        self.allow_read_step()?;
        self.read_watch = None;
        Ok(())
    }

    pub(crate) fn allow_read_step(&self) -> Result<()> {
        if let Some(watch) = &self.read_watch
            && watch.interrupted().map_err(|_| "READ_STATE_UNAVAILABLE")?
        {
            return Err("WINDOW_READ_INTERRUPTED");
        }
        Ok(())
    }
    // Only seek the conversation list after a real selection failure, never
    // from a manual phone operation, a viewer, or the send/receipt path.
    #[cfg(feature = "native-ocr")]
    pub(crate) fn retrying_group(&self, group: &str) -> rusqlite::Result<bool> {
        let Some(watch) = &self.read_watch else {
            return Ok(false);
        };
        watch.db.query_row(
           "SELECT EXISTS(SELECT 1 FROM groups WHERE enabled=1 AND name=? AND error_count>0 AND last_error GLOB 'GROUP_NOT_FOUND:*')",
           [group], |r|r.get(0))
    }
}

#[cfg(all(test, feature = "native-ocr"))]
mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::json;

    #[test]
    fn fs_read_152_pause_or_phone_invalidates_only_the_old_auto_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixture.db");
        let db = Store::open(&path).unwrap();
        let mut window = Window::fixed(0);
        db.ensure_group("fixture", true).unwrap();
        db.connection()
            .execute("UPDATE groups SET enabled=1 WHERE name='fixture'", [])
            .unwrap();
        window.begin_read_watch(Some(&path)).unwrap();
        assert!(!window.retrying_group("fixture").unwrap());
        db.connection()
            .execute(
                "UPDATE groups SET error_count=1,last_error='GROUP_NOT_FOUND:fixture'",
                [],
            )
            .unwrap();
        assert!(window.retrying_group("fixture").unwrap());
        assert!(!window.retrying_group("other").unwrap());
        window.allow_read_step().unwrap();
        db.put("remote:takeover", &json!({"device":"phone"}))
            .unwrap();
        assert_eq!(window.allow_read_step(), Err("WINDOW_READ_INTERRUPTED"));
        assert!(window.finish_navigation().is_err());
        db.put(performance::EPOCH, &json!(1)).unwrap();
        db.connection()
            .execute("DELETE FROM kv WHERE key='remote:takeover'", [])
            .unwrap();
        assert!(window.allow_read_step().is_err());
        assert!(window.end_read_watch().unwrap());
        assert!(!window.retrying_group("fixture").unwrap());
        window.allow_read_step().unwrap();
        window.begin_read_watch(Some(&path)).unwrap();
        window.allow_read_step().unwrap();
        // An entire pause and resume can occur during a slow OCR call.
        db.put(performance::EPOCH, &json!(2)).unwrap();
        assert!(window.allow_read_step().is_err());
        assert!(window.end_read_watch().unwrap());
        window.begin_read_watch(Some(&path)).unwrap();
        db.put("paused", &json!(true)).unwrap();
        assert!(window.allow_read_step().is_err());
        assert!(window.end_read_watch().unwrap());
        db.put("paused", &json!(false)).unwrap();
        window.begin_read_watch(Some(&path)).unwrap();
        window.finish_navigation().unwrap();
        db.put("paused", &json!(true)).unwrap();
        window.allow_read_step().unwrap();
        assert!(!window.end_read_watch().unwrap());
    }
}
