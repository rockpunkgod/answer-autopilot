use super::*;
use crate::cursor::{chat, layout, sidebar};
use blake2::{Blake2b, Digest, digest::consts::U16};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Notice {
    #[default]
    Ordinary,
    FirstUnread,
    Urgent,
}
#[derive(Default)]
struct Task {
    release: f64,
    last_run: f64,
    ready_since: f64,
    runs: u64,
    note: String,
    notice: Notice,
    notified_at: f64,
}
#[derive(Default)]
pub(super) struct Schedule {
    pub current: String,
    tasks: BTreeMap<String, Task>,
    sent_at: HashMap<String, f64>,
    last_scan: f64,
}
#[derive(Clone, Debug)]
pub struct ReadJob {
    pub name: String,
    pub group: String,
    pub kind: &'static str,
    pub priority: u8,
    pub last_run: f64,
    pub(crate) first_unread: bool,
    pub question: Value,
    offset: f64,
}
#[path = "task_table.rs"]
mod task_table;
impl ReadJob {
    pub(crate) fn dispatched(group: &str, question: Value) -> Self {
        let (name, kind) = if question.is_null() {
            (format!("read:{group}"), "read")
        } else {
            ("context".to_owned(), "context")
        };
        Self {
            name,
            kind,
            group: group.into(),
            priority: 0,
            last_run: 0.,
            first_unread: false,
            question,
            offset: 0.,
        }
    }
}
/// What one read of a group leaves for the next one: a viewport error keeps the read position
/// and counts a retry (10 seconds doubling to 300), any other error counts against the group,
/// and a completed read clears both, along with the count of unconfirmed reads.
pub fn record_read(
    db: &Connection,
    g: &str,
    failure: Option<&Error>,
    when: f64,
    at: &str,
) -> Result<()> {
    let key = format!("viewport_retries:{g}");
    let Some(e) = failure else {
        db.execute(
            "UPDATE groups SET last_ok_at=?,last_error=NULL,error_count=0,retry_at=0 WHERE name=?",
            params![at, g],
        )?;
        db.execute(
            "DELETE FROM kv WHERE key IN (?,?)",
            [key, history::unconfirmed_key(g)],
        )?;
        return Ok(());
    };
    let msg = e.to_string();
    if matches!(e, Error::Viewport(_)) {
        let n = ledger::kv(db, &key)?.and_then(|r| r.as_u64()).unwrap_or(0) + 1;
        let delay = (10u64 << (n - 1).min(5)).min(300);
        put(db, &key, &json!(n))?;
        db.execute(
            "UPDATE groups SET last_error=?,retry_at=? WHERE name=?",
            params![msg, when + delay as f64, g],
        )?;
        if n == 3 {
            notice(
                db,
                g,
                None,
                at,
                "WARN",
                &format!("连续三次未能确认视口，保留原读位：{msg}"),
            )?
        }
    } else {
        db.execute("DELETE FROM kv WHERE key=?", [key])?;
        let count = db.query_row(
            "SELECT COALESCE(error_count,0)+1 FROM groups WHERE name=?",
            [g],
            |row| row.get::<_, u64>(0),
        )?;
        let delay = (10u64 << count.saturating_sub(1).min(5)).min(300);
        db.execute(
            "UPDATE groups SET last_error=?,error_count=?,retry_at=? WHERE name=?",
            params![
                msg.chars().take(300).collect::<String>(),
                count,
                when + delay as f64,
                g
            ],
        )?;
        let why = if msg.starts_with("GROUP_NOT_FOUND") {
            let shown = msg
                .split_once('（')
                .map(|(_, s)| s.trim_end_matches('）'))
                .filter(|s| !s.is_empty())
                .map(|s| format!("（{s}）"))
                .unwrap_or_default();
            format!("在企业微信中找不到这个群{shown}，请核对配置群名和当前会话名称")
        } else {
            msg
        };
        notice(
            db,
            g,
            None,
            at,
            "WARN",
            &format!("{g}：{why}，{delay} 秒后再读"),
        )?
    }
    Ok(())
}
impl Reader {
    pub fn mark_sent(&mut self, g: &str) {
        self.scheduling.current = g.into();
        self.scheduling.sent_at.insert(g.into(), epoch());
    }
    pub fn notify(&mut self, g: &str, why: &str, urgent: bool, when: f64) {
        use std::collections::btree_map::Entry;
        let (task, notice) = match self.scheduling.tasks.entry(format!("read:{g}")) {
            Entry::Vacant(entry) if urgent => (entry.insert(Task::default()), Notice::FirstUnread),
            Entry::Vacant(_) => return,
            Entry::Occupied(entry) => {
                let task = entry.into_mut();
                // The sidebar and open chat can both signal before the first ready() call.
                if task.notice == Notice::FirstUnread && task.release == 0. {
                    return;
                }
                (task, if urgent { Notice::Urgent } else { Notice::Ordinary })
            }
        };
        if task.note.is_empty() || notice == Notice::Urgent && task.notice != Notice::Urgent {
            task.note = why.into();
            task.notice = notice;
            task.notified_at = when
        }
    }
    pub fn note_unread(db: &mut Connection, g: &str, count: u32, when: f64) -> Result<()> {
        let key = format!("unread:{g}");
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut e = ledger::kv(&tx, &key)?.unwrap_or_else(|| json!({}));
        let before = e["count"].as_u64().unwrap_or(0);
        let opened = truthy(&e["opened"]);
        let total = if opened {
            before.saturating_add(count.into())
        } else {
            before.max(count.into())
        };
        if total != before || opened {
            e["count"] = total.into();
            e["opened"] = false.into();
            e["at"] = when.into();
            ledger::put(&tx, &key, &e)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn scan(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        st: &Settings,
    ) -> Result<()> {
        let when = epoch();
        if when - self.scheduling.last_scan < 4. {
            return Ok(());
        }
        self.scheduling.last_scan = when;
        let Ok(f) = d.window.capture() else {
            return Ok(());
        };
        let Ok(l) = layout::detect(&f.pixels) else {
            return Ok(());
        };
        let configured = st.values["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<BTreeSet<_>>();
        let groups = rows(db, "SELECT name,enabled FROM groups ORDER BY name", [])?
            .into_iter()
            .filter(|g| crate::duty::group_on(st, g) && configured.contains(s(g, "name")))
            .map(|g| s(&g, "name").to_owned())
            .collect::<Vec<_>>();
        if let Ok(mut ocr) = d.ocr.lock()
            && let Ok(counts) = sidebar::badge_counts(&f.pixels, l.sidebar, &groups, &mut ocr)
        {
            for (g, count) in counts {
                let message = if let Some(n) = count.filter(|&n| n > 0) {
                    Self::note_unread(db, &g, n, when)?;
                    format!("侧栏出现未读角标（{n} 条）")
                } else {
                    "侧栏出现未读角标".into()
                };
                self.notify(&g, &message, true, when)
            }
        }
        let g = self.scheduling.current.clone();
        if groups.contains(&g)
            && let Some(last) = self.last_view.get(&g)
            && let Ok(im) = chat::frame_crop(&f.pixels, l.chat)
        {
            let sig = format!("{:x}", Blake2b::<U16>::digest(im.as_raw()));
            if *last != sig {
                let own = when - self.scheduling.sent_at.get(&g).copied().unwrap_or(0.) < 10.;
                self.notify(
                    &g,
                    if own {
                        "刚发出的消息落到了群里，读回记录"
                    } else {
                        "当前打开的群画面有变化"
                    },
                    !own,
                    when,
                )
            }
        }
        Ok(())
    }
    /// A group's first unread alert breaks ties between ordinary polls only.
    pub fn ready(
        &mut self,
        db: &Connection,
        st: &Settings,
        when: f64,
        on_duty: bool,
    ) -> Result<Vec<ReadJob>> {
        let configured = st.values["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<BTreeSet<_>>();
        let groups = rows(
            db,
            "SELECT name,enabled,retry_at FROM groups ORDER BY name",
            [],
        )?
        .into_iter()
        .filter(|g| configured.contains(s(g, "name")))
        .collect::<Vec<_>>();
        let enabled = groups
            .iter()
            .filter(|g| crate::duty::group_on(st, g))
            .map(|g| s(g, "name"))
            .collect::<BTreeSet<_>>();
        let poll = st.values["poll_seconds"].as_f64().unwrap_or(15.).max(1.);
        self.scheduling.tasks.retain(|k, _| {
            k == "context"
                || k.strip_prefix("read:")
                    .is_some_and(|g| configured.contains(g))
        });
        let mut jobs = vec![];
        for g in groups.iter() {
            let group = s(g, "name");
            let name = format!("read:{group}");
            let task = self.scheduling.tasks.entry(name.clone()).or_default();
            if !enabled.contains(group) {
                task.release = 0.;
                task.notice = Notice::Ordinary;
                task.note.clear();
                task.ready_since = 0.;
                continue;
            }
            let calibrate = ledger::kv(db, &format!("calibrate:{group}"))?.is_some();
            if !on_duty && !calibrate {
                task.notice = Notice::Ordinary;
                task.note.clear();
                task.ready_since = 0.;
                continue;
            }
            if task.release <= 0. {
                task.release = when
            } else {
                task.release = task.release.min(when + poll)
            }
            if !calibrate
                && (g["retry_at"].as_f64().unwrap_or(0.) > when
                    || task.note.is_empty() && task.release > when)
            {
                task.ready_since = 0.;
                continue;
            }
            if task.ready_since <= 0. {
                task.ready_since = when
            }
            let priority =
                if calibrate || task.notice == Notice::Urgent || when - task.ready_since > 30. {
                    3
                } else {
                    1
                };
            let offset = enabled.iter().position(|&n| n == group).unwrap_or(0) as f64 * poll
                / enabled.len() as f64;
            jobs.push(ReadJob {
                name,
                group: group.into(),
                kind: "read",
                priority,
                last_run: task.last_run,
                first_unread: priority == 1 && task.notice == Notice::FirstUnread,
                question: Value::Null,
                offset,
            });
        }
        let context = self.scheduling.tasks.entry("context".into()).or_default();
        if let Some(q) = rows(
            db,
            "SELECT * FROM questions WHERE status='NEEDS_CONTEXT' ORDER BY id",
            [],
        )?
        .into_iter()
        .find(|q| enabled.contains(s(q, "group_name")))
        {
            if context.ready_since <= 0. {
                context.ready_since = when
            }
            jobs.push(ReadJob {
                name: "context".into(),
                group: s(&q, "group_name").into(),
                kind: "context",
                priority: if when - context.ready_since > 30. {
                    3
                } else {
                    2
                },
                last_run: context.last_run,
                first_unread: false,
                question: q,
                offset: 0.,
            });
        } else {
            context.ready_since = 0.
        }
        jobs.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then(a.last_run.total_cmp(&b.last_run))
                .then(b.first_unread.cmp(&a.first_unread))
                .then(a.name.cmp(&b.name))
        });
        Ok(jobs)
    }
    pub fn run_job(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        nav: &mut NativeNavigation,
        st: &Settings,
        job: &ReadJob,
        stop: &AtomicBool,
    ) -> Result<bool> {
        let g = &job.group;
        let time = epoch();
        let task = self.scheduling.tasks.entry(job.name.clone()).or_default();
        task.last_run = time;
        task.runs += 1;
        task.ready_since = 0.;
        let note = std::mem::take(&mut task.note);
        task.notice = Notice::Ordinary;
        if job.kind == "context" {
            let id = job.question["id"].as_i64();
            if let Err(e) = self.fill_context(db, d, nav, st, &job.question, stop) {
                cancelled(stop)?;
                let key = format!("context_attempts:{}", job.question["id"]);
                let n = ledger::kv(db, &key)?.and_then(|v| v.as_u64()).unwrap_or(0) + 1;
                put(db, &key, &json!(n))?;
                notice(
                    db,
                    g,
                    id,
                    &now(),
                    "WARN",
                    &format!("{g}：往前找题面失败（第 {n} 次）：{e}"),
                )?;
                if n >= 2 {
                    db.execute("UPDATE questions SET status='READY',context_searched=1 WHERE id=? AND status='NEEDS_CONTEXT'",[id])?;
                }
                return Ok(false);
            }
            return Ok(true);
        }
        if !note.is_empty() {
            notice(
                db,
                g,
                None,
                &now(),
                "INFO",
                &format!(
                    "{g}：{note}，开始读取（从检测到调度 {:.2} 秒）",
                    time - task.notified_at
                ),
            )?
        }
        activity(db, g, None, &format!("读取 {g} 的新消息"))?;
        let failure = self.read_group(db, d, nav, st, g, stop).err();
        if failure.is_some() {
            cancelled(stop)?;
        }
        record_read(db, g, failure.as_ref(), epoch(), &now())?;
        if failure.is_some() {
            return Ok(false);
        }
        let now_time = epoch();
        let poll = st.values["poll_seconds"].as_f64().unwrap_or(15.).max(1.);
        let task = self.scheduling.tasks.get_mut(&job.name).unwrap();
        if task.release <= now_time {
            task.release = now_time + poll - (now_time - job.offset).rem_euclid(poll)
        }
        Ok(true)
    }
    pub fn tick(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        nav: &mut NativeNavigation,
        st: &Settings,
        stop: &AtomicBool,
    ) -> Result<Option<String>> {
        cancelled(stop)?;
        self.scan(db, d, st)?;
        let jobs = self.ready(
            db,
            st,
            epoch(),
            crate::duty::in_duty(st, chrono::Utc::now()),
        )?;
        if let Some(job) = jobs.first() {
            self.run_job(db, d, nav, st, job, stop)?;
            Ok(Some(job.group.clone()))
        } else {
            Ok(None)
        }
    }
}
