//! Recover one writing request without restarting the earlier essays.
//! Keep exact model replies only after the owning draft passed its checks.
//! A hit returns through the regular genre, summary and delivery pipeline.
use crate::{
    brain::{Request, Transport},
    cursor::ledger::kv,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) struct WritingRetry<'a, T> {
    inner: &'a mut T,
    db: &'a Connection,
    id: i64,
    revision: Option<f64>,
    progress: Option<Value>,
    staged: Vec<(String, Value)>,
}

/// The scheduler also sees manual skips, supplements, terminal failures
/// and work left behind by an interrupted worker.
pub(crate) fn prune(db: &Connection) -> rusqlite::Result<()> {
    // Do not reserve a write lock when no multi-essay batch is active.
    if !db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM kv WHERE key GLOB 'writing_progress:[0-9]*')")?
        .query_row([], |r| r.get::<_, bool>(0))?
    {
        return Ok(());
    }
    db.prepare_cached("DELETE FROM kv WHERE key GLOB 'writing_progress:[0-9]*'
    AND NOT EXISTS (SELECT 1 FROM questions WHERE id=CAST(substr(kv.key,length('writing_progress:')+1) AS INTEGER)
      AND status IN ('ANSWERING','CLASSIFIED')
      AND updated_at=CASE WHEN json_valid(kv.value) THEN json_extract(kv.value,'$.revision') END)")?.execute([])?;
    Ok(())
}

fn key(id: i64) -> String {
    format!("writing_progress:{id}")
}

impl<'a, T> WritingRetry<'a, T> {
    pub(super) fn new(
        inner: &'a mut T,
        db: &'a Connection,
        id: i64,
        revision: Option<f64>,
        batch: bool,
    ) -> Self {
        let progress = (batch && revision.is_some()).then(|| {
            kv(db, &key(id))
                .ok()
                .flatten()
                .filter(|p| p["revision"].as_f64() == revision && p["replies"].is_object())
                .unwrap_or_else(|| json!({"revision":revision,"replies":{}}))
        });
        Self {
            inner,
            db,
            id,
            revision,
            progress,
            staged: Vec::new(),
        }
    }
    fn persist(&self) {
        let Some(progress) = &self.progress else {
            return;
        };
        // Advisory checkpoint. A busy database must not discard a complete
        // answer or turn a cache miss into another paid attempt.
        let _ = self.db.execute(
            "INSERT INTO kv(key,value) SELECT ?,? WHERE EXISTS
             (SELECT 1 FROM questions WHERE id=? AND status='ANSWERING' AND updated_at IS ?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key(self.id), progress.to_string(), self.id, self.revision],
        );
    }

    fn current(&self) -> Result<bool, String> {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE id=? AND status='ANSWERING' AND updated_at IS ?)",
         params![self.id,self.revision],|r|r.get(0)).map_err(|e|e.to_string())
    }
}

impl<T: Transport> Transport for WritingRetry<'_, T> {
    fn complete(&mut self, request: Request<'_>, messages: &[Value]) -> Result<String, String> {
        // Only the capped writing-image branch of Teacher::answer. Leave
        // inventory, classification, verdicts and text-only answers alone.
        if request.purpose != "answer"
            || request.json
            || request.max_tokens != Some(24_000)
            || !messages.iter().any(|m| m["content"].is_array())
        {
            return self.inner.complete(request, messages);
        }
        if !self.current()? {
            return Err("作文工单已更新".into());
        }
        let digest = if let Some(progress) = &mut self.progress {
            // Includes official model, all text, order, source restrictions
            // and actual original image bytes. No prompt or image is stored.
            let mut hash = Sha256::new();
            serde_json::to_writer(
                &mut hash,
                &(self.id, self.revision, request.model, messages),
            )
            .map_err(|e| e.to_string())?;
            let digest = format!("{:x}", hash.finalize());
            if let Some(hit) = progress["replies"]
                .as_object_mut()
                .and_then(|m| m.shift_remove(&digest))
            {
                // Re-run all checks before trusting this hit again. If an
                // updated validator rejects it the next attempt must be fresh.
                self.persist();
                if hit["resize"] == true {
                    self.staged.push((digest, hit));
                    return Err("HTTP_400".into());
                }
                if let Some(body) = hit.as_str().filter(|s| !s.trim().is_empty()) {
                    let answer = body.to_owned();
                    self.staged.push((digest, hit));
                    return Ok(answer);
                }
            }
            Some(digest)
        } else {
            None
        };
        let reply = match self.inner.complete(request, messages) {
            Err(e) if e == "LENGTH" && self.current()? => self.inner.complete(
                Request {
                    max_tokens: Some(32_000),
                    ..request
                },
                messages,
            )?,
            Err(e) if e == "HTTP_400" => {
                if let Some(digest) = digest {
                    // Only a later, successfully frozen reduced image can
                    // commit this instruction to reuse the 1600px route.
                    self.staged.push((digest, json!({"resize":true})));
                }
                return Err(e);
            }
            other => other?,
        };
        if let Some(digest) = digest
            && !reply.trim().is_empty()
        {
            self.staged.push((digest, reply.clone().into()));
        }
        Ok(reply)
    }

    fn writing_checked(&mut self, accepted: bool) {
        let staged = std::mem::take(&mut self.staged);
        if !accepted || staged.is_empty() {
            return;
        }
        let Some(progress) = &mut self.progress else {
            return;
        };
        for (digest, text) in staged {
            progress["replies"][digest] = text;
        }
        self.persist();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    #[derive(Default)]
    struct Trace {
        calls: Vec<(String, u64)>,
        truncate: usize,
        resize: bool,
    }
    impl Transport for Trace {
        fn complete(&mut self, request: Request<'_>, messages: &[Value]) -> Result<String, String> {
            let name = messages[0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            self.calls
                .push((name.clone(), request.max_tokens.unwrap_or(0)));
            if std::mem::take(&mut self.resize) {
                return Err("HTTP_400".into());
            }
            if self.truncate > 0 {
                self.truncate -= 1;
                Err("LENGTH".into())
            } else {
                Ok(format!("反馈{}/{}", name, self.calls.len()))
            }
        }
    }
    fn request() -> Request<'static> {
        Request {
            model: "合成写作模型",
            json: false,
            timeout: 600,
            attempts: 4,
            max_tokens: Some(24_000),
            purpose: "answer",
            effort: None,
        }
    }
    fn pages(label: &str, original: &str) -> [Value; 1] {
        [
            json!({"role":"user","content":[{"type":"text","text":label},{"type":"image_url","image_url":{"url":original}}]}),
        ]
    }
    fn store() -> Store {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store.connection().execute("INSERT INTO questions(id,group_name,student,status,updated_at) VALUES(1,'示例群','学生甲','ANSWERING',7.25)",[]).unwrap();
        store
    }
    #[test]
    fn fs_ticket_075_length_retries_only_the_unfinished_essay() {
        let s = store();
        let db = s.connection();
        let mut trace = Trace::default();
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        for name in ["甲", "乙", "丙"] {
            if name == "丙" {
                client.inner.truncate = 1;
            }
            let response = client
                .complete(request(), &pages(name, "synthetic-image"))
                .unwrap();
            assert!(response.contains(name));
            client.writing_checked(true);
        }
        assert_eq!(
            trace.calls,
            [
                ("甲".into(), 24_000),
                ("乙".into(), 24_000),
                ("丙".into(), 24_000),
                ("丙".into(), 32_000)
            ]
        );
        assert!(
            !kv(db, &key(1))
                .unwrap()
                .unwrap()
                .to_string()
                .contains("synthetic-image")
        );
    }
    #[test]
    fn fs_ticket_076_two_truncations_preserve_only_checked_replies() {
        let s = store();
        let db = s.connection();
        let mut trace = Trace::default();
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        let one = pages("甲", "a");
        let two = pages("乙", "b");
        let three = pages("丙", "c");
        let draft = client.complete(request(), &one).unwrap();
        client.writing_checked(true);
        let declined = client.complete(request(), &two).unwrap();
        client.writing_checked(false);
        client.inner.truncate = 2;
        assert_eq!(client.complete(request(), &three).unwrap_err(), "LENGTH");
        assert_eq!(client.inner.calls.len(), 4);
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        assert_eq!(client.complete(request(), &one).unwrap(), draft);
        assert_eq!(client.inner.calls.len(), 4);
        assert_ne!(client.complete(request(), &two).unwrap(), declined);
        assert!(client.complete(request(), &three).unwrap().contains("丙"));
        assert_eq!(trace.calls.len(), 6);
    }
    #[test]
    fn fs_ticket_077_new_source_or_revision_never_uses_an_old_draft() {
        let s = store();
        let db = s.connection();
        let mut trace = Trace::default();
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        let first = pages("甲", "a");
        let prior = client.complete(request(), &first).unwrap();
        client.writing_checked(true);
        assert_ne!(
            client
                .complete(request(), &pages("甲", "different"))
                .unwrap(),
            prior
        );
        assert_ne!(
            client
                .complete(
                    Request {
                        model: "changed",
                        ..request()
                    },
                    &first
                )
                .unwrap(),
            prior
        );
        let old = kv(db, &key(1)).unwrap();
        db.execute("UPDATE questions SET updated_at=8.0 WHERE id=1", [])
            .unwrap();
        client.writing_checked(true);
        assert_eq!(kv(db, &key(1)).unwrap(), old);
        assert!(client.complete(request(), &first).is_err());
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(8.), true);
        assert_ne!(client.complete(request(), &first).unwrap(), prior);
        client.inner.truncate = 1;
        assert_eq!(
            client
                .complete(
                    Request {
                        purpose: "inventory_writing",
                        ..request()
                    },
                    &first
                )
                .unwrap_err(),
            "LENGTH"
        );
        assert_eq!(client.inner.calls.len(), 5);
        db.execute("UPDATE questions SET status='SKIPPED' WHERE id=1", [])
            .unwrap();
        client.writing_checked(true);
        assert_eq!(kv(db, &key(1)).unwrap(), old);
        assert!(client.complete(request(), &first).is_err());
        assert_eq!(trace.calls.len(), 5);
    }

    #[test]
    fn fs_ticket_078_resize_and_rejected_hit_do_not_loop() {
        let s = store();
        let db = s.connection();
        let mut trace = Trace {
            resize: true,
            ..Default::default()
        };
        let source = pages("甲", "original");
        let smaller = pages("甲", "smaller");
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        assert_eq!(client.complete(request(), &source).unwrap_err(), "HTTP_400");
        let body = client.complete(request(), &smaller).unwrap();
        assert!(kv(db, &key(1)).unwrap().is_none());
        client.writing_checked(true);
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        assert_eq!(client.complete(request(), &source).unwrap_err(), "HTTP_400");
        assert_eq!(client.complete(request(), &smaller).unwrap(), body);
        assert_eq!(client.inner.calls.len(), 2);
        // A clean-up or genre check can invalidate the reused model response.
        client.writing_checked(false);
        let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
        assert_ne!(client.complete(request(), &source).unwrap(), body);
        assert_eq!(trace.calls.len(), 3);
    }
    #[test]
    fn fs_ticket_079_scheduler_discards_replies_after_manual_or_terminal_changes() {
        for status in [
            "SKIPPED",
            "HUMAN",
            "FAILED",
            "COLLECTING",
            "SENT",
            "ANSWERED",
            "CLASSIFIED",
            "ANSWERING",
        ] {
            let s = store();
            let db = s.connection();
            let mut trace = Trace::default();
            let mut client = WritingRetry::new(&mut trace, db, 1, Some(7.25), true);
            client
                .complete(request(), &pages("甲", "original"))
                .unwrap();
            client.writing_checked(true);
            assert!(kv(db, &key(1)).unwrap().is_some());
            db.execute("UPDATE questions SET status=? WHERE id=1", [status])
                .unwrap();
            prune(db).unwrap();
            assert_eq!(
                kv(db, &key(1)).unwrap().is_some(),
                matches!(status, "ANSWERING" | "CLASSIFIED")
            );
            db.execute("UPDATE questions SET updated_at=8.0 WHERE id=1", [])
                .unwrap();
            prune(db).unwrap();
            assert!(kv(db, &key(1)).unwrap().is_none());
        }
    }
}
