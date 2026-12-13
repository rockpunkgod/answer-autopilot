//! Keep three model workers available without running two copies of the same ticket.
use super::*;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, mpsc},
    thread,
};

type Input = (Job, Settings);
pub struct Pool {
    sender: Option<mpsc::Sender<Input>>,
    inflight: Arc<Mutex<HashSet<Job>>>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl Pool {
    pub fn start(
        job: impl Fn(Job, &Settings) -> Result<(), String> + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Input>();
        let receiver = Arc::new(Mutex::new(receiver));
        let inflight = Arc::new(Mutex::new(HashSet::<Job>::new()));
        let job = Arc::new(job);
        let mut pool = Self {
            sender: Some(sender),
            inflight: inflight.clone(),
            workers: Vec::new(),
        };
        for i in 0..3 {
            let (rx, pending, run) = (receiver.clone(), inflight.clone(), job.clone());
            pool.workers
                .push(
                    thread::Builder::new()
                        .name(format!("model-{i}"))
                        .spawn(move || {
                            loop {
                                let incoming = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                                let Ok((id, cfg)) = incoming else { break };
                                let outcome =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        run(id, &cfg)
                                    }));
                                let err = match outcome {
                                    Ok(Ok(())) => None,
                                    Ok(Err(e)) => Some(e),
                                    Err(_) => Some("模型线程异常退出本轮处理".into()),
                                };
                                if let Some(error) = err {
                                    crate::service::log::Log::new(&cfg.home).write(
                                        "ERROR",
                                        "autopilot",
                                        &format!("工单任务 {id:?}：{error}"),
                                    )
                                }
                                pending
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .remove(&id);
                            }
                        })?,
                );
        }
        Ok(pool)
    }
    /// Includes jobs already queued and those finishing their durable result.
    pub fn is_idle(&self) -> bool {
        self.inflight.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn tick(&self, cfg: &Settings, store: &mut Store) -> Result<(), String> {
        self.tick_except(cfg, store, None)
    }
    /// As `tick`, but tickets of `busy`, the group the window is reading right now, stay in
    /// collection: a message still being read in could otherwise restart a ticket already sent
    /// to the model.
    pub fn tick_except(
        &self,
        cfg: &Settings,
        store: &mut Store,
        busy: Option<&str>,
    ) -> Result<(), String> {
        // The marker and the make-up ticket must survive interruption together.
        {
            let tx = store
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            if kv(&tx, "paused").map_err(|e| e.to_string())?.as_ref().is_some_and(truthy) {
                return Ok(());
            }
            let marker = rows(
                &tx,
                "SELECT key FROM kv WHERE key GLOB 'photo_coverage:[0-9]*' ORDER BY rowid LIMIT 1",
                [],
            )
            .map_err(|e| e.to_string())?
            .pop();
            if let Some(v) = marker {
                let key = s(&v["key"]);
                if let Some(id) = key
                    .strip_prefix("photo_coverage:")
                    .and_then(|x| x.parse().ok())
                {
                    crate::service::question_review::queue_missing_photos(&tx, id)
                        .map_err(|e| e.message)?;
                }
                tx.execute("DELETE FROM kv WHERE key=?", [key])
                    .map_err(|e| e.to_string())?;
            }
            #[cfg(feature = "native-ocr")]
            super::makeup::scan(&tx, cfg, Utc::now()).map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        let jobs = super::scheduled(store, cfg, Utc::now(), busy).map_err(|e| e.to_string())?;
        let sender = self.sender.as_ref().ok_or("模型工作队列已关闭")?;
        for job in jobs {
            let mut ids = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if !ids.insert(job) {
                continue;
            }
            if sender
                .send((
                    job,
                    Settings {
                        home: cfg.home.clone(),
                        values: cfg.values.clone(),
                    },
                ))
                .is_err()
            {
                ids.remove(&job);
                return Err("模型工作队列已关闭".into());
            }
        }
        Ok(())
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.sender.take();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fs_infra_015_the_group_being_read_keeps_its_tickets_in_collection() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
        for group in ["fixture-busy", "fixture-idle"] {
            store
                .connection()
                .execute(
                    "INSERT INTO questions(group_name,student,status,created_at,updated_at) VALUES(?,'合成学生','COLLECTING','2026-01-01T00:00:00+09:00',1.0)",
                    [group],
                )
                .unwrap();
        }
        let cfg = Settings::load(dir.path());
        let pool = Pool::start(|_, _| Ok(())).unwrap();
        let status = |store: &Store, group: &str| {
            store
                .connection()
                .query_row(
                    "SELECT status FROM questions WHERE group_name=?",
                    [group],
                    |r| r.get::<_, String>(0),
                )
                .unwrap()
        };
        pool.tick_except(&cfg, &mut store, Some("fixture-busy"))
            .unwrap();
        assert_eq!(status(&store, "fixture-busy"), "COLLECTING");
        assert_ne!(status(&store, "fixture-idle"), "COLLECTING");
        // Once the read ends, the next ordinary tick settles it as before.
        pool.tick(&cfg, &mut store).unwrap();
        assert_ne!(status(&store, "fixture-busy"), "COLLECTING");
    }
}
