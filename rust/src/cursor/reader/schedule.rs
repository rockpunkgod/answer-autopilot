use super::*;
use crate::cursor::{chat, layout, navigation::reactions::ReactionView, sidebar, wecom::Frame};
use blake2::{Blake2b, Digest, digest::consts::U16};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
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
    wake: f64,
    observed_view: Option<String>,
    candidate_view: Option<(f64, String)>,
    last_run: f64,
    ready_since: f64,
    runs: u64,
    // Give an overdue delivery one turn, then finish this read even under
    // continuous delivery load and even if another notice was received.
    resume: bool,
    note: String,
    notice: Notice,
    notified_at: f64,
}
#[derive(Default)]
pub(super) struct Schedule {
    pub current: String,
    pub(super) animation: Option<ReactionView>,
    tasks: BTreeMap<String, Task>,
    sent_at: HashMap<String, Instant>,
    last_scan: f64,
    clock: Option<(f64, Instant)>,
    deferred: BTreeMap<String, schedule_clock::Adjustment>,
    client_ready_since: Option<f64>,
    badges: BTreeMap<String, Option<u32>>,
    missing_badges: BTreeSet<String>,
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
#[path = "schedule_clock.rs"]
mod schedule_clock;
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
const MIN_READ_INTERVAL: f64 = 10.;

pub(super) fn retry_delay(count: u64) -> f64 {
    (10u64 << count.saturating_sub(1).min(5)).min(300) as f64
}

impl Schedule {
    fn client_available(&mut self, when: f64) {
        self.client_ready_since.get_or_insert(when);
    }

    fn client_missing(&mut self) {
        self.client_ready_since = None;
        self.animation = None;
    }
}

pub(super) fn delivery_due(db: &Connection, st: &Settings, group: &str, when: f64) -> Result<bool> {
    let (_, groups) = crate::cursor::kernel::enabled(db, st)?;
    let delay = st.values["answer_delay_seconds"].as_f64().unwrap_or(300.);
    let work = crate::cursor::queue::schedule(db, &groups, when, delay, true)?;
    // A local answer could become due between yielding and the next turn.
    Ok(!work.ready.is_empty() && !work.due.contains_key(group))
}

impl Task {
    fn may_yield(&mut self, job: &ReadJob) -> bool {
        // A routed request has no local dispatcher that can take the turn.
        !std::mem::take(&mut self.resume) && job.priority > 0
    }

    fn resume_read(&mut self, when: f64) {
        // Keep a pending read even if the badge disappeared on selection.
        // A newly observed unread can still upgrade this ordinary notice.
        self.last_run = when;
        self.notified_at = when;
        self.resume = true;
        self.note = "上次滚动时有到期消息，继续核对读位".into();
        self.notice = Notice::Ordinary;
        self.ready_since = 0.;
    }

    fn start(&mut self, when: f64) -> String {
        self.candidate_view = None;
        self.last_run = when;
        self.runs += 1;
        self.ready_since = 0.;
        self.notice = Notice::Ordinary;
        std::mem::take(&mut self.note)
    }

    fn wake_at(
        &self,
        db: &Connection,
        st: &Settings,
        group: &Value,
        when: f64,
        calibrate: bool,
        client_ready_since: Option<f64>,
    ) -> Result<f64> {
        let retry = group["retry_at"].as_f64().unwrap_or(0.);
        let floor = if self.runs > 0 {
            self.last_run + MIN_READ_INTERVAL
        } else {
            0.
        };
        let signaled = !self.note.is_empty();
        if retry <= 0. {
            return Ok(if calibrate || signaled {
                floor
            } else {
                floor.max(self.release)
            });
        }
        let name = s(group, "name");
        // Losing the window during repaint is a viewport error. That path
        // leaves an older error_count in place, so use its own retry counter.
        let viewport_count = ledger::kv(db, &format!("viewport_retries:{name}"))?
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0);
        let failed_at = viewport_count
            .or_else(|| group["error_count"].as_u64().filter(|&n| n > 0))
            .map(|n| retry - retry_delay(n));
        let earliest = if self.runs == 0 {
            failed_at.map_or(floor, |t| t + MIN_READ_INTERVAL)
        } else {
            floor
        };
        if calibrate {
            return Ok(earliest);
        }
        // A valid sidebar after a missing window releases only failures from
        // before that recovery. Repeated good frames must not cancel a new retry.
        if group["last_error"] == "WECOM_NOT_RUNNING"
            && let (Some(since), Some(failed)) = (client_ready_since, failed_at)
            // On restart the first sidebar and a repaired retry can share
            // the first clock sample. Never reuse it after a new read.
            && (since > failed || self.runs == 0 && (since - failed).abs() < 1e-6)
            && since > self.last_run
            && since <= when
        {
            return Ok(floor.max(failed + MIN_READ_INTERVAL));
        }
        let mut due = retry;
        if viewport_count.is_some() {
            if signaled {
                due = earliest;
            }
            if group["last_error"] == history::UNCONFIRMED
                && let Some(wait) = ledger::kv(db, &history::unconfirmed_key(name))?
                && let Some(since) = wait["since"].as_f64().filter(|&t| t <= when)
            {
                let deadline = since + history::unconfirmed_budget(st);
                let reads = wait["reads"].as_u64().unwrap_or(0);
                // Leave a slot for each remaining quick read and the short search.
                let slots = 4u64.saturating_sub(reads);
                due = due.min(deadline - slots as f64 * MIN_READ_INTERVAL);
                if reads >= 3 && when.max(due) > deadline - MIN_READ_INTERVAL {
                    due = deadline;
                }
            }
            due = due.max(earliest);
        }
        Ok(due.max(floor))
    }
}

/// How often a chat is read again by itself after its badge counted more
/// messages than the read found.
pub(super) const SHORT_READS: u64 = 3;
fn short_key(g: &str) -> String {
    format!("unread_short:{g}")
}
/// Messages a badge counted that the re-reads did not find either. They lie between the read
/// position and whatever the next badge counts, so the next read looks for that position even
/// when it is older than the resync limit (`history::select_view`).
pub(super) fn owed_key(g: &str) -> String {
    format!("unread_owed:{g}")
}
/// Close that note once the read that looked for the messages has been stored. Until then a
/// failed or interrupted read leaves it for the next one.
pub(super) fn settle_owed(
    db: &Connection,
    g: &str,
    outcome: Option<&read_anchor::Owed>,
    at: &str,
) -> Result<()> {
    use read_anchor::Owed;
    let Some(outcome) = outcome else { return Ok(()) };
    db.execute("DELETE FROM kv WHERE key=?", [owed_key(g)])?;
    let how = match outcome {
        Owed::Found => return Ok(()),
        Owed::Missing(pages) => format!("回查 {pages} 屏仍未找到"),
        Owed::Abandoned => "三次回查都没能翻完".to_owned(),
    };
    notice(
        db,
        g,
        None,
        at,
        "WARN",
        &format!("{g}：之前角标显示的未读消息{how}，按当前画面继续，请核对是否漏收"),
    )
}
/// Note a read that found fewer messages than the badge counted, or what a
/// follow-up read (which has no badge) found. While messages are still missing,
/// returns the re-reads already made and how many are missing.
pub(super) fn short_read(
    db: &Connection,
    g: &str,
    expected: usize,
    found: usize,
    first: bool,
) -> Result<Option<(u64, usize)>> {
    let key = short_key(g);
    let waiting = ledger::kv(db, &key)?;
    let settled = |db: &Connection| -> Result<Option<(u64, usize)>> {
        db.execute("DELETE FROM kv WHERE key=?", [&key])?;
        Ok(None)
    };
    let (tries, missing) = if expected > 0 {
        if first {
            return settled(db);
        }
        if found >= expected {
            // A later badge was read in full. What an earlier read missed is still
            // missing unless this read brought more than its badge counted.
            let Some(wait) = waiting else { return Ok(None) };
            let left = (wait["missing"].as_u64().unwrap_or(0) as usize).saturating_sub(found - expected);
            if left == 0 {
                return settled(db);
            }
            put(db, &key, &json!({"missing":left,"tries":wait["tries"],"pending":true}))?;
            return Ok(None);
        }
        (0, expected - found)
    } else {
        let Some(wait) = waiting else { return Ok(None) };
        let missing = wait["missing"].as_u64().unwrap_or(0) as usize;
        if found >= missing {
            return settled(db);
        }
        (wait["tries"].as_u64().unwrap_or(0), missing - found)
    };
    put(db, &key, &json!({"missing":missing,"tries":tries,"pending":true}))?;
    Ok(Some((tries, missing)))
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
        // A read that came up short of its badge is followed by its own re-reads.
        let mut follow = 0.;
        let short = short_key(g);
        // The key is there until the missing messages are read. A re-read that saw
        // an unchanged screen never reaches `short_read`, and still counts.
        if let Some(mut wait) = ledger::kv(db, &short)? {
            let tries = wait["tries"].as_u64().unwrap_or(0) + 1;
            if tries <= SHORT_READS {
                wait["tries"] = json!(tries);
                wait["pending"] = json!(false);
                put(db, &short, &wait)?;
                follow = when + [8., 20., 45.].get(tries as usize - 1).copied().unwrap_or(45.);
            } else {
                db.execute("DELETE FROM kv WHERE key=?", [&short])?;
                put(db, &owed_key(g), &json!({"missing":wait["missing"],"since":when}))?;
                notice(
                    db,
                    g,
                    None,
                    at,
                    "WARN",
                    &format!("{g}：角标显示的未读消息还有 {} 条没读到，已自动再读 {SHORT_READS} 次，请留意是否漏收", wait["missing"]),
                )?
            }
        }
        db.execute(
            "UPDATE groups SET last_ok_at=?,last_error=NULL,error_count=0,retry_at=? WHERE name=?",
            params![at, follow, g],
        )?;
        db.execute(
            "DELETE FROM kv WHERE key IN (?,?,?)",
            [key, history::unconfirmed_key(g), history::search_key(g)],
        )?;
        return Ok(());
    };
    let msg = e.to_string();
    if matches!(e, Error::Viewport(_)) {
        let n = ledger::kv(db, &key)?.and_then(|r| r.as_u64()).unwrap_or(0) + 1;
        let delay = retry_delay(n);
        put(db, &key, &json!(n))?;
        db.execute(
            "UPDATE groups SET last_error=?,retry_at=? WHERE name=?",
            params![msg, when + delay, g],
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
        let count = if msg.starts_with(history::RELOCATING) {
            let last_id = reader_data::latest_on_screen(db, g)?;
            let attempts = history::missed_searches(db, g, last_id)? + 1;
            put(
                db,
                &history::search_key(g),
                &json!({"last_id":last_id, "misses":attempts}),
            )?;
            attempts
        } else {
            db.query_row(
                "SELECT COALESCE(error_count,0)+1 FROM groups WHERE name=?",
                [g],
                |row| row.get::<_, u64>(0),
            )?
        };
        let delay = retry_delay(count);
        db.execute(
            "UPDATE groups SET last_error=?,error_count=?,retry_at=? WHERE name=?",
            params![
                msg.chars().take(300).collect::<String>(),
                count,
                when + delay,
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
        self.scheduling.animation = None;
        self.scheduling.current = g.into();
        self.scheduling.sent_at.insert(g.into(), Instant::now());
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
                (
                    task,
                    if urgent {
                        Notice::Urgent
                    } else {
                        Notice::Ordinary
                    },
                )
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
        // An absolute badge can grow while a previous opened batch is
        // still waiting for intake. Count only the growth of this batch.
        let prior = if opened {
            before.max(e["above"].as_u64().unwrap_or(0))
        } else {
            e["prior"].as_u64().unwrap_or(0).min(before)
        };
        let total = before.max(prior.saturating_add(count.into()));
        if total != before || opened {
            e["prior"] = prior.into();
            e["count"] = total.into();
            e["opened"] = false.into();
            e["at"] = when.into();
            ledger::put(&tx, &key, &e)?;
        }
        tx.commit()?;
        Ok(())
    }
    fn observe_badges(
        &mut self,
        db: &mut Connection,
        mut counts: BTreeMap<String, Option<u32>>,
        backing_off: &BTreeSet<&str>,
        when: f64,
    ) -> Result<()> {
        for (g, count) in &mut counts {
            if let Some(n) = count.filter(|&n| n > 0) {
                Self::note_unread(db, g, n, when)?;
            }
            let previous = self.scheduling.badges.get(g);
            let known = previous.copied().flatten();
            let increased = known.zip(*count).is_some_and(|(old, new)| new > old);
            if !backing_off.contains(g.as_str()) || previous.is_none() || increased {
                let message = match count {
                    Some(n) => format!("侧栏出现未读角标（{n} 条）"),
                    None => "侧栏出现未读角标".into(),
                };
                self.notify(g, &message, true, when);
            }
            // A visible badge with unreadable digits retains its last legible count.
            *count = count.or(known);
        }
        // One missed sidebar row is insufficient evidence that a badge disappeared.
        let mut missing = BTreeSet::new();
        for (g, count) in &self.scheduling.badges {
            if backing_off.contains(g.as_str())
                && !counts.contains_key(g)
                && !self.scheduling.missing_badges.contains(g)
            {
                counts.insert(g.clone(), *count);
                missing.insert(g.clone());
            }
        }
        self.scheduling.badges = counts;
        self.scheduling.missing_badges = missing;
        Ok(())
    }

    pub(super) fn set_read_view(&mut self, g: &str, signature: Option<String>) {
        self.scheduling.animation = None;
        if let Some(sig) = signature {
            self.last_view.insert(g.to_owned(), sig);
        } else {
            self.last_view.remove(g);
        }
        if let Some(task) = self.scheduling.tasks.get_mut(&format!("read:{g}")) {
            task.observed_view = None;
            task.candidate_view = None;
        }
    }

    pub(super) fn remember_observed_view(&mut self, g: &str, sig: String) {
        let task = self
            .scheduling
            .tasks
            .entry(format!("read:{g}"))
            .or_default();
        task.observed_view = Some(sig);
        task.candidate_view = None;
    }

    fn observe_view(
        &mut self,
        g: &str,
        sig: String,
        backing_off: bool,
        previous_scan: f64,
        when: f64,
    ) {
        let task = self
            .scheduling
            .tasks
            .entry(format!("read:{g}"))
            .or_default();
        let read = self.last_view.get(g);
        let observed = task.observed_view.as_ref();
        let baseline = if backing_off {
            observed.or(read)
        } else {
            read.or(observed)
        };
        let changed = baseline.is_some_and(|last| last != &sig);
        // Only an observation of this group on the immediately preceding scan can confirm it.
        let previous = task.candidate_view.take();
        if backing_off
            && changed
            && !previous.is_some_and(|(at, last)| at == previous_scan && last == sig)
        {
            task.candidate_view = Some((when, sig));
            return;
        }
        task.observed_view = Some(sig);
        if changed {
            let own = self.scheduling.recently_sent(g, Instant::now());
            self.notify(
                g,
                if own {
                    "刚发出的消息落到了群里，读回记录"
                } else {
                    "当前打开的群画面有变化"
                },
                !own,
                when,
            );
        }
    }

    pub(super) fn same_read(&self, group: &str, signature: &str, unread: usize) -> bool {
        unread == 0
            && self
                .last_view
                .get(group)
                .is_some_and(|last| last == signature)
    }

    fn scan_view(
        &mut self,
        frame: &Frame,
        layout: crate::cursor::controls::Layout,
        animation_allowed: bool,
        backing_off: bool,
        previous_scan: f64,
        when: f64,
    ) {
        let g = self.scheduling.current.clone();
        let Ok(im) = chat::frame_crop(&frame.pixels, layout.chat) else {
            self.scheduling.animation = None;
            return;
        };
        // The sidebar was already processed. Only suppress the extra wakeup
        // from this view, leaving pending notices and polling deadlines intact.
        if animation_allowed
            && !backing_off
            && !self.scheduling.badges.contains_key(&g)
            && !self.scheduling.recently_sent(&g, Instant::now())
            && self
                .scheduling
                .animation
                .as_ref()
                .is_some_and(|view| view.unchanged_or_animated(&g, frame, layout, &im))
        {
            return;
        }
        self.scheduling.animation = None;
        let sig = format!("{:x}", Blake2b::<U16>::digest(im.as_raw()));
        self.observe_view(&g, sig, backing_off, previous_scan, when);
    }

    pub fn scan(
        &mut self,
        db: &mut Connection,
        d: &mut DesktopWindow,
        st: &Settings,
    ) -> Result<()> {
        let when = epoch();
        self.scheduling.sync_clock(db, st, when, Instant::now())?;
        if when - self.scheduling.last_scan < 4. {
            return Ok(());
        }
        let previous_scan = std::mem::replace(&mut self.scheduling.last_scan, when);
        let f = match d.window.capture() {
            Ok(f) => f,
            Err("WECOM_NOT_RUNNING") => {
                self.scheduling.client_missing();
                return Ok(());
            }
            Err(_) => return Ok(()),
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
        let enabled = rows(
            db,
            "SELECT name,enabled,retry_at FROM groups ORDER BY name",
            [],
        )?;
        let backing_off = enabled
            .iter()
            .filter(|g| g["retry_at"].as_f64().unwrap_or(0.) > when)
            .map(|g| s(g, "name"))
            .collect::<BTreeSet<_>>();
        let groups = enabled
            .iter()
            .filter(|g| crate::duty::group_on(st, g) && configured.contains(s(g, "name")))
            .map(|g| s(g, "name").to_owned())
            .collect::<Vec<_>>();
        let sidebar_checked = if let Ok(mut ocr) = d.ocr.lock()
            && let Ok(counts) = sidebar::badge_counts(&f.pixels, l.sidebar, &groups, &mut ocr)
        {
            self.observe_badges(db, counts, &backing_off, when)?;
            true
        } else {
            false
        };
        if sidebar_checked {
            self.scheduling.client_available(when);
        }
        let g = &self.scheduling.current;
        if groups.contains(g) {
            self.scan_view(
                &f,
                l,
                sidebar_checked,
                backing_off.contains(g.as_str()),
                previous_scan,
                when,
            );
        } else {
            self.scheduling.animation = None;
        }
        Ok(())
    }
    /// A group's first unread alert breaks ties between ordinary polls only.
    pub fn ready(&mut self, db: &Connection, st: &Settings, when: f64) -> Result<Vec<ReadJob>> {
        self.scheduling.sync_clock(db, st, when, Instant::now())?;
        let configured = st.values["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<BTreeSet<_>>();
        let mut groups = rows(
            db,
            "SELECT name,enabled,retry_at,last_error,error_count FROM groups ORDER BY name",
            [],
        )?
        .into_iter()
        .filter(|g| configured.contains(s(g, "name")))
        .collect::<Vec<_>>();
        self.scheduling.resume_groups(db, st, &mut groups, when)?;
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
            if task.release <= 0. {
                task.release = when
            } else {
                task.release = task.release.min(when + poll)
            }
            task.wake = task.wake_at(
                db,
                st,
                g,
                when,
                calibrate,
                self.scheduling.client_ready_since,
            )?;
            if task.wake > when {
                task.ready_since = 0.;
                continue;
            }
            if task.ready_since <= 0. {
                task.ready_since = when
            }
            let priority = if calibrate
                || task.notice == Notice::Urgent
                || when - task.ready_since > 30.
                || !task.note.is_empty() && g["retry_at"].as_f64().unwrap_or(0.) > when
            {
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
        context.wake = 0.;
        context.note.clear();
        let candidates = rows(
            db,
            "SELECT q.*, EXISTS(SELECT 1 FROM kv WHERE key='review:'||q.id) AS pending_review
             FROM questions q WHERE status='NEEDS_CONTEXT' ORDER BY id",
            [],
        )?;
        let next = candidates.into_iter().find(|q| {
            if !enabled.contains(s(q, "group_name")) {
                return false;
            }
            if truthy(&q["pending_review"]) {
                if context.note.is_empty() {
                    context.note = format!("#{} 等待核对学生补发", q["id"]);
                }
                return false;
            }
            let due = q["next_try_at"].as_f64().unwrap_or(0.);
            if due <= when {
                return true;
            }
            if context.wake <= 0. || due < context.wake {
                context.wake = due;
                context.note = format!("#{} 等待重试补查聊天记录", q["id"]);
            }
            false
        });
        if let Some(q) = next {
            context.note.clear();
            context.wake = 0.;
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
        self.scheduling.sync_before_result(
            db,
            st,
            time,
            Instant::now(),
            (job.kind == "context").then_some(&job.question),
        )?;
        let task = self.scheduling.tasks.entry(job.name.clone()).or_default();
        let note = task.start(time);
        if job.kind == "context" {
            d.window.begin_read_watch(nav.db_path.as_deref())?;
            let found = self.fill_context(db, d, nav, st, &job.question, stop);
            let interrupted = d.window.end_read_watch()?;
            return match found {
                Ok(applied) => Ok(applied),
                Err(_) if interrupted => Ok(false),
                Err(e) => {
                    cancelled(stop)?;
                    let when = self
                        .scheduling
                        .before_context_retry(db, st, &job.question)?;
                    context::failed(db, &job.question, &e, when)?;
                    Ok(false)
                }
            };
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
        let can_yield = task.may_yield(job);
        d.window.begin_read_watch(nav.db_path.as_deref())?;
        let outcome = self.read_pass(db, d, nav, st, g, stop, can_yield);
        let interrupted = d.window.end_read_watch()?;
        if !matches!(outcome, Ok(true)) {
            cancelled(stop)?;
        }
        // If the clock changed during OCR, translate the previous deadlines
        // before recording the result in the new time frame.
        let finished = epoch();
        self.scheduling
            .sync_clock(db, st, finished, Instant::now())?;
        if matches!(outcome, Ok(false)) || interrupted && outcome.is_err() {
            let task = self.scheduling.tasks.entry(job.name.clone()).or_default();
            task.resume_read(finished);
            if interrupted {
                task.note = "窗口已交还，继续核对读位".into();
            }
            return Ok(false);
        }
        let failure = outcome.err();
        record_read(db, g, failure.as_ref(), finished, &now())?;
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
        let jobs = self.ready(db, st, epoch())?;
        if let Some(job) = jobs.first() {
            self.run_job(db, d, nav, st, job, stop)?;
            Ok(Some(job.group.clone()))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cursor::kernel::select_job, store::Store};

    const GROUP: &str = "fixture";
    const START: f64 = 1000.;

    fn fixture() -> (tempfile::TempDir, Store, Settings, Reader) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("fixture.db")).unwrap();
        let mut st = Settings::load(dir.path());
        st.values["groups"] = json!([GROUP]);
        st.values["test_mode"] = json!(false);
        let db = store.connection();
        db.execute("INSERT INTO groups(name,enabled) VALUES(?,1)", [GROUP])
            .unwrap();
        put(db, &format!("viewport_retries:{GROUP}"), &json!(5)).unwrap();
        record_read(
            db,
            GROUP,
            Some(&Error::Viewport("合成视口错误".into())),
            START,
            "fixture",
        )
        .unwrap();
        (dir, store, st, Reader::default())
    }

    // AA-196, 2026-12-18 02:06: the badge showed one unread message, the screen only a
    // time row. The read ended with a warning and nobody read the chat again.
    #[test]
    fn fs_read_161_a_read_short_of_its_badge_is_followed_by_its_own_rereads() {
        let (_home, store, _st, _reader) = fixture();
        let db = store.connection();
        let retry = || db.query_row("SELECT retry_at FROM groups", [], |r| r.get::<_, f64>(0)).unwrap();
        // Badge 1, nothing read: three re-reads at 8, 20 and 45 seconds, then it gives up.
        assert_eq!(short_read(db, GROUP, 1, 0, false).unwrap(), Some((0, 1)));
        let mut now = START;
        for (tries, delay) in [(1, 8.), (2, 20.), (3, 45.)] {
            record_read(db, GROUP, None, now, "fixture").unwrap();
            assert_eq!(retry(), now + delay);
            now += delay;
            // The second re-read sees an unchanged screen and never gets here.
            if tries != 2 {
                assert_eq!(short_read(db, GROUP, 0, 0, false).unwrap(), Some((tries, 1)));
            }
        }
        record_read(db, GROUP, None, now, "fixture").unwrap();
        assert_eq!(retry(), 0.);
        assert_eq!(short_read(db, GROUP, 0, 0, false).unwrap(), None);
        let warned: String = db.query_row("SELECT text FROM events WHERE level='WARN' ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert!(warned.contains("已自动再读 3 次，请留意是否漏收"), "{warned}");
        // What was not found stays on record for the next read of this chat.
        assert_eq!(ledger::kv(db, &owed_key(GROUP)).unwrap().unwrap(), json!({"missing":1,"since":now}));
        // Another student's message read in full does not end the search for the first.
        assert_eq!(short_read(db, GROUP, 1, 0, false).unwrap(), Some((0, 1)));
        assert_eq!(short_read(db, GROUP, 2, 2, false).unwrap(), None);
        record_read(db, GROUP, None, START, "fixture").unwrap();
        assert_eq!(retry(), START + 8.);
        assert_eq!(short_read(db, GROUP, 2, 3, false).unwrap(), None);
        record_read(db, GROUP, None, START, "fixture").unwrap();
        assert_eq!(retry(), 0.);
        // The first re-read finds the message: nothing further is scheduled.
        assert_eq!(short_read(db, GROUP, 2, 1, false).unwrap(), Some((0, 1)));
        record_read(db, GROUP, None, START, "fixture").unwrap();
        assert_eq!(retry(), START + 8.);
        assert_eq!(short_read(db, GROUP, 0, 1, false).unwrap(), None);
        record_read(db, GROUP, None, START + 8., "fixture").unwrap();
        assert_eq!(retry(), 0.);
        // A first read of a chat, or a read that met its badge, starts nothing.
        assert_eq!(short_read(db, GROUP, 3, 0, true).unwrap(), None);
        assert_eq!(short_read(db, GROUP, 3, 3, false).unwrap(), None);
    }

    #[test]
    fn fs_read_133_a_yield_preserves_unread_and_resumes_without_waiting_a_full_poll() {
        let (_home, store, mut st, mut reader) = fixture();
        let db = store.connection();
        record_read(db, GROUP, None, START, "fixture").unwrap();
        st.values["poll_seconds"] = json!(120.);
        st.values["answer_delay_seconds"] = json!(300.);
        let unread = format!("unread:{GROUP}");
        let cursor = format!("read_boundary:{GROUP}");
        put(db, &unread, &json!({"count":3,"opened":true})).unwrap();
        put(db, &cursor, &json!({"version":6,"position":"stable"})).unwrap();
        db.execute("INSERT INTO questions(id,group_name,student,status,ack_state,ack_at) VALUES(1,?,'fixture','ANSWERED','SENT',?)",params![GROUP,START]).unwrap();
        assert!(!delivery_due(db, &st, "other", START + 299.).unwrap());
        assert!(delivery_due(db, &st, "other", START + 300.).unwrap());
        assert!(!delivery_due(db, &st, GROUP, START + 300.).unwrap());
        put(db, "review:1", &json!(true)).unwrap();
        assert!(!delivery_due(db, &st, "other", START + 300.).unwrap());
        db.execute("INSERT INTO questions(id,group_name,student,status,ack_state) VALUES(2,?,'fixture2','CLASSIFYING','DUE')",[GROUP]).unwrap();
        assert!(delivery_due(db, &st, "other", START + 5.).unwrap());
        assert!(!delivery_due(db, &st, GROUP, START + 5.).unwrap());
        st.values["groups"] = json!([GROUP, "other"]);
        db.execute("INSERT INTO groups(name,enabled) VALUES('other',1)", []).unwrap();
        db.execute("INSERT INTO questions(id,group_name,status,student,ack_state,ack_at) VALUES(3,'other','ANSWERED','fixture3','SENT',?)",[START]).unwrap();
        assert!(!delivery_due(db, &st, "other", START + 299.).unwrap());
        db.execute("UPDATE groups SET enabled=0 WHERE name='other'", []).unwrap();
        let last = START + 12.;
        let task = reader
            .scheduling
            .tasks
            .entry(format!("read:{GROUP}"))
            .or_default();
        task.release = last + 120.;
        task.start(START);
        task.resume_read(last);
        assert!(reader.ready(db, &st, last + 9.).unwrap().is_empty());
        let ready = reader.ready(db, &st, last + 10.).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].group, GROUP);
        reader.notify(GROUP, "新角标", true, last + 10.);
        let task = reader.scheduling.tasks.get_mut(&ready[0].name).unwrap();
        task.start(last + 10.);
        assert!(!task.may_yield(&ready[0]));
        assert!(task.may_yield(&ready[0]));
        assert!(!task.may_yield(&ReadJob::dispatched(GROUP, Value::Null)));
        assert_eq!(
            ledger::kv(db, &unread).unwrap().unwrap(),
            json!({"count":3,"opened":true})
        );
        assert_eq!(
            ledger::kv(db, &cursor).unwrap().unwrap(),
            json!({"version":6,"position":"stable"})
        );
        assert!(
            ledger::kv(db, &format!("viewport_retries:{GROUP}"))
                .unwrap()
                .is_none()
        );
        db.execute("UPDATE groups SET enabled=0", []).unwrap();
        assert!(!delivery_due(db, &st, "other", START + 301.).unwrap());
    }

    fn start_read(reader: &mut Reader, when: f64) {
        reader
            .scheduling
            .tasks
            .entry(format!("read:{GROUP}"))
            .or_default()
            .start(when);
    }

    fn dispatched(reader: &mut Reader, db: &Connection, st: &Settings, when: f64) -> bool {
        let jobs = reader.ready(db, st, when).unwrap();
        select_job(&jobs, &Default::default(), &Default::default())
            == Some(("read:fixture".into(), false))
    }

    #[test]
    fn fs_read_078_animation_keeps_badges_deadlines_and_new_questions() {
        let (_dir, mut store, mut st, mut reader) = fixture();
        let db = store.connection_mut();
        st.values["poll_seconds"] = json!(120);
        record_read(db, GROUP, None, START, "fixture").unwrap();
        start_read(&mut reader, START);
        reader
            .scheduling
            .tasks
            .get_mut("read:fixture")
            .unwrap()
            .release = START + 120.;
        let (read, mut scan) = ReactionView::sample();
        let sig = read.signature();
        reader.scheduling.current = GROUP.into();
        reader.set_read_view(GROUP, Some(sig.clone()));
        reader.scheduling.animation = ReactionView::from_read(GROUP, &read);
        for i in 1..=30 {
            let when = START + 4. * f64::from(i);
            let frame = if i % 2 == 0 { &read.frame } else { &scan };
            reader.scan_view(frame, read.layout, true, false, when - 4., when);
            assert_eq!(dispatched(&mut reader, db, &st, when), i == 30);
        }
        assert!(reader.same_read(GROUP, &sig, 0));
        assert!(!reader.same_read(GROUP, &sig, 1));
        assert_eq!(reader.last_view[GROUP], sig);
        start_read(&mut reader, START + 120.);
        reader
            .scheduling
            .tasks
            .get_mut("read:fixture")
            .unwrap()
            .release = START + 240.;
        reader
            .observe_badges(
                db,
                BTreeMap::from([(GROUP.into(), Some(1))]),
                &BTreeSet::new(),
                START + 132.,
            )
            .unwrap();
        reader.scan_view(&scan, read.layout, true, false, START + 128., START + 132.);
        assert!(dispatched(&mut reader, db, &st, START + 132.));
        assert_eq!(
            ledger::kv(db, "unread:fixture").unwrap().unwrap()["count"],
            1
        );
        start_read(&mut reader, START + 132.);
        reader.scheduling.badges.clear();
        reader.scheduling.animation = ReactionView::from_read(GROUP, &read);
        reader.notify(GROUP, "unread", true, START + 143.);
        reader.scan_view(&scan, read.layout, true, false, START + 140., START + 144.);
        assert!(dispatched(&mut reader, db, &st, START + 144.));
        start_read(&mut reader, START + 144.);
        // No badge. A new student question changes a pixel below the pair.
        let line = ((read.layout.chat.bottom as usize - 1) * scan.pixels.width + 79) * 3;
        scan.pixels.rgb[line] ^= 1;
        reader.scan_view(&scan, read.layout, true, false, START + 152., START + 156.);
        assert!(dispatched(&mut reader, db, &st, START + 156.));
        assert!(reader.scheduling.animation.is_none());
        assert_eq!(reader.last_view[GROUP], sig);
        reader.scheduling.animation = ReactionView::from_read(GROUP, &read);
        scan.pixels.rgb[line] ^= 1;
        start_read(&mut reader, START + 156.);
        reader.scan_view(&scan, read.layout, false, false, START + 164., START + 168.);
        assert!(dispatched(&mut reader, db, &st, START + 168.));
        assert!(reader.scheduling.animation.is_none());
        reader.scheduling.animation = ReactionView::from_read(GROUP, &read);
        reader.mark_sent(GROUP);
        assert!(reader.scheduling.animation.is_none());
        reader.scheduling.animation = ReactionView::from_read(GROUP, &read);
        reader.set_read_view(GROUP, None);
        assert!(reader.scheduling.animation.is_none());
    }

    #[test]
    fn fs_read_091_badges_advance_only_after_verified_selection() {
        let (_dir, mut store, _, _) = fixture();
        let db = store.connection_mut();
        let count = |db: &Connection| ledger::kv(db, "unread:fixture").unwrap().unwrap();
        Reader::note_unread(db, GROUP, 3, START).unwrap();
        for badge in [None, Some(3)] {
            let failed = select_unread(db, GROUP, badge, || {
                Err(Error::Navigation("WECOM_NOT_RUNNING".into()))
            });
            assert!(failed.is_err());
            Reader::note_unread(db, GROUP, 3, START + 1.).unwrap();
            assert_eq!(count(db)["count"], 3);
            assert!(!truthy(&count(db)["opened"]));
        }
        let failed = select_unread(db, GROUP, Some(5), || {
            Err(Error::Viewport("title mismatch".into()))
        });
        assert!(failed.is_err());
        assert_eq!(count(db)["count"], 5);
        let selected = select_unread(db, GROUP, Some(5), || Ok(())).unwrap();
        assert_eq!(selected["count"], 5);
        assert!(truthy(&selected["opened"]));
        for (i, n) in [1, 1, 2, 1, 2].into_iter().enumerate() {
            Reader::note_unread(db, GROUP, n, START + 10. + i as f64).unwrap();
            assert_eq!(count(db)["count"], if i < 2 { 6 } else { 7 });
        }
        // A second connection has only persisted state, like a fresh reader.
        let mut fresh = Connection::open(db.path().unwrap()).unwrap();
        Reader::note_unread(&mut fresh, GROUP, 4, START + 30.).unwrap();
        assert_eq!(count(db)["count"], 9);
        put(db, "unread:fixture", &json!({"count":7, "above":10})).unwrap();
        Reader::note_unread(db, GROUP, 2, START + 32.).unwrap();
        let old = select_unread(db, GROUP, None, || Ok(())).unwrap();
        assert_eq!(old["count"], 7);
        assert_eq!(old["above"], 10);
        Reader::note_unread(db, GROUP, 1, START + 40.).unwrap();
        assert_eq!(count(db)["count"], 11);
        Reader::note_unread(db, GROUP, 2, START + 41.).unwrap();
        assert_eq!(count(db)["count"], 12);
        put(db, "unread:fixture", &json!({"above":7, "opened":true})).unwrap();
        Reader::note_unread(db, GROUP, 1, START + 42.).unwrap();
        assert_eq!(count(db)["count"], 8);
    }

    #[test]
    fn fs_read_095_navigation_preserves_batch_across_send_and_readback() {
        let (_dir, mut store, _, _) = fixture();
        let db = store.connection_mut();
        let path = Path::new(db.path().unwrap()).to_path_buf();
        Reader::note_unread(db, GROUP, 3, START).unwrap();
        assert!(
            select_with_pending(Some(&path), GROUP, || {
                Err(Error::Navigation("GROUP_NOT_FOUND".into()))
            })
            .is_err()
        );
        Reader::note_unread(db, GROUP, 3, START + 1.).unwrap();
        select_with_pending(Some(&path), GROUP, || Ok(())).unwrap();
        Reader::note_unread(db, GROUP, 2, START + 2.).unwrap();
        let saved = ledger::kv(db, "unread:fixture").unwrap().unwrap();
        assert_eq!(saved["count"], 5);
        select_with_pending(Some(&path), "other", || Ok(())).unwrap();
        assert_eq!(ledger::kv(db, "unread:fixture").unwrap(), Some(saved));
        assert!(ledger::kv(db, "unread:other").unwrap().is_none());
    }

    #[test]
    fn fs_read_096_search_budget_tracks_the_actual_message_tail() {
        let (_dir, store, _, _) = fixture();
        let db = store.connection();
        let miss = Error::Navigation(history::RELOCATING.to_owned());
        for offset in [0., 10.] {
            record_read(db, GROUP, Some(&miss), START + offset, "fixture").unwrap();
        }
        assert_eq!(history::missed_searches(db, GROUP, 0).unwrap(), 2);
        // One new row committed before a failure prevented save_boundary.
        db.execute(
            "INSERT INTO messages(group_name,side,sender,kind,role) VALUES(?,'left','甲','text','student')",
            [GROUP],
        ).unwrap();
        let last = reader_data::latest_on_screen(db, GROUP).unwrap();
        assert_ne!(last, 0);
        assert_eq!(history::missed_searches(db, GROUP, last).unwrap(), 0);
        record_read(db, GROUP, Some(&miss), START + 30., "fixture").unwrap();
        assert_eq!(history::missed_searches(db, GROUP, last).unwrap(), 1);
    }

    #[test]
    fn fs_read_103_clock_restart_bounds_only_the_affected_read_retry() {
        for (error, delay, early) in [
            (Error::Navigation("WECOM_NOT_RUNNING".into()), 300., true),
            (Error::Viewport("WECOM_NOT_RUNNING".into()), 300., true),
            (Error::Navigation("GROUP_NOT_FOUND".into()), 300., false),
            (Error::Viewport("unsettled".into()), 300., false),
            (Error::Navigation("first".into()), 10., false),
        ] {
            let (_dir, store, st, mut reader) = fixture();
            let db = store.connection();
            if delay == 300. {
                db.execute("UPDATE groups SET error_count=5", []).unwrap();
            }
            record_read(db, GROUP, Some(&error), 10_000., "fixture").unwrap();
            let now = if delay == 300. { 6404. } else { 9940. };
            let due = if early { now + 10. } else { now + delay };
            reader.scheduling.client_available(now);
            let jobs = reader.ready(db, &st, now).unwrap();
            assert!(jobs.is_empty());
            let (table, _) = reader.table(db, &st, now, &jobs).unwrap();
            assert_eq!(table[0]["wait"], (due - now) as i64, "{error}");
            assert!(!dispatched(&mut reader, db, &st, due - 0.1));
            assert!(dispatched(&mut reader, db, &st, due));
            // A second restart cannot move the corrected deadline again.
            let mut fresh = Reader::default();
            fresh.scheduling.client_available(now + 1.);
            assert!(!dispatched(&mut fresh, db, &st, due - 0.1));
            assert!(dispatched(&mut fresh, db, &st, due));
            if early {
                start_read(&mut reader, due);
                record_read(db, GROUP, Some(&error), due + 1., "fixture").unwrap();
                reader.scheduling.client_available(due + 15.);
                assert!(!dispatched(&mut reader, db, &st, due + 15.));
            }
        }
    }

    #[test]
    fn fs_read_106_running_clock_preserves_scan_and_read_intervals_across_two_rollbacks() {
        use std::time::Duration;
        let (_dir, mut store, st, mut reader) = fixture();
        let db = store.connection_mut();
        let initial = Instant::now();
        let sent = initial - Duration::from_secs(11);
        let t = 10_000.;
        record_read(db, GROUP, None, t, "fixture").unwrap();
        reader.scheduling.sync_clock(db, &st, t, initial).unwrap();
        reader.scheduling.last_scan = t;
        reader.scheduling.client_available(t - 20.);
        reader.scheduling.sent_at.insert(GROUP.into(), sent);
        start_read(&mut reader, t);
        let task = reader.scheduling.tasks.get_mut("read:fixture").unwrap();
        task.release = t + 120.;
        task.candidate_view = Some((t, "previous".into()));
        reader.set_read_view(GROUP, Some("original".into()));
        reader
            .scheduling
            .sync_clock(db, &st, 6402., initial + Duration::from_secs(2))
            .unwrap();
        assert_eq!(reader.scheduling.last_scan, 6400.);
        assert_eq!(reader.table(db, &st, 6402., &[]).unwrap().1, 2.);
        reader
            .observe_badges(
                db,
                BTreeMap::from([(GROUP.into(), Some(1))]),
                &BTreeSet::new(),
                6402.,
            )
            .unwrap();
        reader
            .scheduling
            .sync_clock(db, &st, 5809., initial + Duration::from_secs(9))
            .unwrap();
        let state = &reader.scheduling;
        let task = &state.tasks["read:fixture"];
        assert_eq!(state.client_ready_since, Some(5780.));
        assert!(state.recently_sent(GROUP, sent + Duration::from_secs(9)));
        assert!(!state.recently_sent(GROUP, sent + Duration::from_secs(10)));
        assert_eq!(task.last_run, 5800.);
        assert_eq!(task.release, 5920.);
        assert_eq!(task.notified_at, 5802.);
        assert!(task.candidate_view.is_none());
        assert!(!dispatched(&mut reader, db, &st, 5809.));
        assert!(dispatched(&mut reader, db, &st, 5810.));
        start_read(&mut reader, 5810.);
        reader.observe_view(GROUP, "actual new chat".into(), false, 5806., 5810.);
        assert!(reader.scheduling.tasks["read:fixture"].notice == Notice::Urgent);
        assert!(!dispatched(&mut reader, db, &st, 5819.99));
        assert!(dispatched(&mut reader, db, &st, 5820.));
    }

    #[test]
    fn fs_read_107_clock_keeps_elapsed_backoff_and_only_real_recovery_wakes_groups() {
        use std::time::Duration;
        for recovered in [false, true] {
            let (_dir, store, st, mut reader) = fixture();
            let db = store.connection();
            let t = Instant::now();
            reader.scheduling.sync_clock(db, &st, 10_000., t).unwrap();
            reader.scheduling.client_available(9999.);
            start_read(&mut reader, 10_000.);
            let error = Error::Navigation("WECOM_NOT_RUNNING".into());
            db.execute("UPDATE groups SET error_count=5", []).unwrap();
            record_read(db, GROUP, Some(&error), 10_000., "fixture").unwrap();
            let retry = || {
                db.query_row("SELECT retry_at FROM groups", [], |r| r.get::<_, f64>(0))
                    .unwrap()
            };
            assert_eq!(retry(), 10_300.);
            reader
                .scheduling
                .sync_clock(db, &st, 6430., t + Duration::from_secs(30))
                .unwrap();
            assert_eq!(retry(), 6700.);
            reader.scheduling.client_available(6431.);
            assert!(!dispatched(&mut reader, db, &st, 6431.));
            if recovered {
                reader.scheduling.client_missing();
                reader.scheduling.client_available(6432.);
                assert!(dispatched(&mut reader, db, &st, 6432.));
            } else {
                assert!(!dispatched(&mut reader, db, &st, 6699.99));
                assert!(dispatched(&mut reader, db, &st, 6700.));
            }
            let read_at = if recovered { 6432. } else { 6700. };
            start_read(&mut reader, read_at);
            // A rollback during that read must not shift the subsequent result twice.
            let instant = reader.scheduling.clock.unwrap().1;
            let after = read_at - 600. + 5.;
            reader
                .scheduling
                .sync_clock(db, &st, after, instant + Duration::from_secs(5))
                .unwrap();
            record_read(db, GROUP, Some(&error), after, "fixture").unwrap();
            assert_eq!(retry(), after + 300.);
            assert!(!dispatched(&mut reader, db, &st, after + 299.99));
            assert!(dispatched(&mut reader, db, &st, after + 300.));
        }
    }

    #[test]
    fn fs_read_109_clock_applies_deferred_group_repair_on_resume() {
        for restarted in [false, true] {
            let (_dir, store, mut st, mut reader) = fixture();
            let db = store.connection();
            let base = Instant::now();
            let failure = Error::Navigation("WECOM_NOT_RUNNING".into());
            if !restarted {
                reader
                    .scheduling
                    .sync_clock(db, &st, 10_000., base)
                    .unwrap();
                start_read(&mut reader, 10_000.);
            }
            db.execute("UPDATE groups SET error_count=5", []).unwrap();
            record_read(db, GROUP, Some(&failure), 10_000., "fixture").unwrap();
            st.values["test_mode"] = json!(true);
            st.values["test_group"] = json!("isolated");
            reader
                .scheduling
                .sync_clock(db, &st, 6404., base + std::time::Duration::from_secs(4))
                .unwrap();
            assert!(!dispatched(&mut reader, db, &st, 6404.));
            let retry = || {
                db.query_row("SELECT retry_at FROM groups", [], |r| r.get::<_, f64>(0))
                    .unwrap()
            };
            assert_eq!(retry(), 10_300.);
            reader.scheduling.client_available(6404.);
            st.values["test_mode"] = json!(false);
            assert_eq!(dispatched(&mut reader, db, &st, 6410.), !restarted);
            assert!(dispatched(&mut reader, db, &st, 6414.));
            assert_eq!(retry(), if restarted { 6704. } else { 6700. });
        }
    }

    #[test]
    fn fs_read_112_slow_poll_and_clock_change_during_a_send_preserve_intervals() {
        use std::time::Duration;
        let (_dir, store, st, mut reader) = fixture();
        let db = store.connection();
        let tick = Instant::now();
        let failure = Error::Navigation("GROUP_NOT_FOUND".into());
        reader
            .scheduling
            .sync_clock(db, &st, 10_000., tick)
            .unwrap();
        start_read(&mut reader, 10_000.);
        record_read(db, GROUP, Some(&failure), 10_000., "fixture").unwrap();
        // Four seconds to the next screenshot, two more for the workbench query.
        reader
            .scheduling
            .sync_clock(db, &st, 10_004., tick + Duration::from_secs(4))
            .unwrap();
        reader
            .scheduling
            .sync_clock(db, &st, 10_006., tick + Duration::from_secs(6))
            .unwrap();
        assert!(!dispatched(&mut reader, db, &st, 10_009.99));
        assert!(dispatched(&mut reader, db, &st, 10_010.));
        let before = reader.scheduling.clock.unwrap().1;
        reader.mark_sent(GROUP);
        let sent = reader.scheduling.sent_at[GROUP];
        reader
            .scheduling
            .sync_clock(db, &st, 6412., before + Duration::from_secs(2))
            .unwrap();
        assert_eq!(reader.scheduling.sent_at[GROUP], sent);
        assert!(
            reader
                .scheduling
                .recently_sent(GROUP, sent + Duration::from_secs(9))
        );
        assert!(
            !reader
                .scheduling
                .recently_sent(GROUP, sent + Duration::from_secs(10))
        );
    }

    #[test]
    fn fs_read_088_reopened_client_releases_only_the_missing_window_backoff_once() {
        let (_dir, store, st, mut reader) = fixture();
        let db = store.connection();
        let failure = Error::Navigation("WECOM_NOT_RUNNING".into());
        db.execute("UPDATE groups SET error_count=5", []).unwrap();
        record_read(db, GROUP, Some(&failure), START, "fixture").unwrap();
        assert!(!dispatched(&mut reader, db, &st, START + 30.));
        reader.scheduling.client_available(START + 31.);
        assert!(dispatched(&mut reader, db, &st, START + 31.));
        start_read(&mut reader, START + 31.);
        record_read(db, GROUP, Some(&failure), START + 32., "fixture").unwrap();
        reader.scheduling.client_available(START + 60.);
        assert!(!dispatched(&mut reader, db, &st, START + 60.));
        reader.scheduling.client_missing();
        assert!(!dispatched(&mut reader, db, &st, START + 61.));
        reader.scheduling.client_available(START + 62.);
        assert!(dispatched(&mut reader, db, &st, START + 62.));

        // A restarted worker has no in-memory last_run. The persisted error
        // still enforces the ten-second floor before advancing the retry.
        let mut restarted = Reader::default();
        restarted.scheduling.client_available(START + 33.);
        assert!(!dispatched(&mut restarted, db, &st, START + 41.));
        assert!(dispatched(&mut restarted, db, &st, START + 42.));
        db.execute("UPDATE groups SET enabled=0", []).unwrap();
        assert!(!dispatched(&mut restarted, db, &st, START + 43.));
        db.execute("UPDATE groups SET enabled=1", []).unwrap();
        for error in [
            Error::Navigation("GROUP_NOT_FOUND".into()),
            Error::Navigation("WECOM_NOT_RESPONDING".into()),
            Error::Viewport("unsettled".into()),
        ] {
            if matches!(error, Error::Viewport(_)) {
                put(db, &format!("viewport_retries:{GROUP}"), &json!(5)).unwrap();
            }
            record_read(db, GROUP, Some(&error), START + 65., "fixture").unwrap();
            reader.scheduling.client_missing();
            reader.scheduling.client_available(START + 90.);
            assert!(!dispatched(&mut reader, db, &st, START + 90.));
        }
    }

    #[test]
    fn fs_read_089_missing_during_repaint_uses_the_viewport_failure_time() {
        let (_dir, store, st, mut reader) = fixture();
        let db = store.connection();
        db.execute("UPDATE groups SET error_count=2", []).unwrap();
        let key = format!("viewport_retries:{GROUP}");
        let failure = Error::Viewport("WECOM_NOT_RUNNING".into());
        put(db, &key, &json!(0)).unwrap();
        record_read(db, GROUP, Some(&failure), START, "fixture").unwrap();
        reader.scheduling.client_available(START + 1.);
        assert!(!dispatched(&mut reader, db, &st, START + 1.));
        assert!(dispatched(&mut reader, db, &st, START + 10.));

        // A longer viewport retry may wake once after a real recovery.
        put(db, &key, &json!(5)).unwrap();
        record_read(db, GROUP, Some(&failure), START + 20., "fixture").unwrap();
        reader.scheduling.client_missing();
        reader.scheduling.client_available(START + 21.);
        assert!(!dispatched(&mut reader, db, &st, START + 29.));
        assert!(dispatched(&mut reader, db, &st, START + 30.));

        let mut restarted = Reader::default();
        put(db, &format!("calibrate:{GROUP}"), &json!(true)).unwrap();
        assert!(!dispatched(&mut restarted, db, &st, START + 29.));
        assert!(dispatched(&mut restarted, db, &st, START + 30.));
    }

    #[test]
    fn fs_read_053_only_new_signals_interrupt_viewport_backoff() {
        let (_dir, store, st, mut reader) = fixture();
        let db = store.connection();
        reader.set_read_view(GROUP, Some("successful read".into()));
        // Each scan sees a different frame, or goes back to the original one.
        let mut previous_scan = START;
        for sig in ["a", "b", "successful read", "c", "d", "e"] {
            let when = previous_scan + 4.;
            reader.observe_view(GROUP, sig.into(), true, previous_scan, when);
            assert!(!dispatched(&mut reader, db, &st, when));
            previous_scan = when;
        }
        // One scan missed the chat crop. Two consecutive usable scans confirm the change.
        let when = previous_scan + 8.;
        reader.observe_view(GROUP, "e".into(), true, when - 4., when);
        assert!(!dispatched(&mut reader, db, &st, when));
        reader.observe_view(GROUP, "e".into(), true, when, when + 4.);
        assert!(dispatched(&mut reader, db, &st, when + 4.));
        start_read(&mut reader, when + 4.);
        reader.observe_view(GROUP, "e".into(), true, when + 4., when + 8.);
        assert!(!dispatched(&mut reader, db, &st, when + 20.));
        assert!(!dispatched(&mut reader, db, &st, START + 299.));
        assert!(dispatched(&mut reader, db, &st, START + 300.));
    }

    #[test]
    fn fs_read_053_navigation_discards_the_read_view_and_pending_change() {
        for backing_off in [true, false] {
            let (_dir, store, st, mut reader) = fixture();
            let db = store.connection();
            if !backing_off {
                record_read(db, GROUP, None, START, "fixture").unwrap();
            }
            reader.set_read_view(GROUP, Some("before navigation".into()));
            reader.remember_observed_view(GROUP, "previous observation".into());
            reader.observe_view(GROUP, "restored".into(), true, START, START + 4.);
            // Both history scrolling/restoration and fill_context invalidate the view.
            reader.set_read_view(GROUP, None);
            reader.observe_view(
                GROUP,
                "restored".into(),
                backing_off,
                START + 4.,
                START + 8.,
            );
            assert!(reader.scheduling.tasks["read:fixture"].note.is_empty());
            assert_eq!(
                reader.scheduling.tasks["read:fixture"]
                    .observed_view
                    .as_deref(),
                Some("restored")
            );
            reader.observe_view(
                GROUP,
                "restored".into(),
                backing_off,
                START + 8.,
                START + 12.,
            );
            assert!(!reader.last_view.contains_key(GROUP));
            assert!(reader.scheduling.tasks["read:fixture"].note.is_empty());
            reader
                .scheduling
                .sent_at
                .insert(GROUP.into(), Instant::now());
            reader.observe_view(
                GROUP,
                "own reply".into(),
                backing_off,
                START + 12.,
                START + 16.,
            );
            if backing_off {
                assert!(!dispatched(&mut reader, db, &st, START + 16.));
                reader.observe_view(GROUP, "own reply".into(), true, START + 16., START + 20.);
            }
            assert!(
                reader.scheduling.tasks["read:fixture"]
                    .note
                    .contains("读回记录")
            );
            assert!(dispatched(&mut reader, db, &st, START + 20.));
        }
    }

    #[test]
    fn fs_read_053_only_badge_appearance_or_growth_interrupts_backoff() {
        let (_dir, mut store, st, mut reader) = fixture();
        let db = store.connection_mut();
        let backoff = BTreeSet::from([GROUP]);
        let badge = |count| BTreeMap::from([(GROUP.to_owned(), count)]);
        reader
            .observe_badges(db, badge(Some(3)), &backoff, START + 1.)
            .unwrap();
        assert!(!dispatched(&mut reader, db, &st, START + 9.));
        assert!(dispatched(&mut reader, db, &st, START + 10.));
        start_read(&mut reader, START + 10.);
        for (i, count) in [None, Some(3), None, Some(3)].into_iter().enumerate() {
            let when = START + 20. + i as f64 * 4.;
            reader
                .observe_badges(db, badge(count), &backoff, when)
                .unwrap();
            assert!(!dispatched(&mut reader, db, &st, when));
        }
        reader
            .observe_badges(db, badge(Some(5)), &backoff, START + 40.)
            .unwrap();
        assert!(dispatched(&mut reader, db, &st, START + 40.));
        start_read(&mut reader, START + 40.);
        reader
            .observe_badges(db, badge(Some(2)), &backoff, START + 50.)
            .unwrap();
        assert!(!dispatched(&mut reader, db, &st, START + 50.));
        // A missed OCR row followed by the same badge is not a new unread signal.
        reader
            .observe_badges(db, BTreeMap::new(), &backoff, START + 54.)
            .unwrap();
        reader
            .observe_badges(db, badge(Some(2)), &backoff, START + 58.)
            .unwrap();
        assert!(!dispatched(&mut reader, db, &st, START + 58.));
        for when in [START + 62., START + 66.] {
            reader
                .observe_badges(db, BTreeMap::new(), &backoff, when)
                .unwrap();
            assert!(!dispatched(&mut reader, db, &st, when));
        }
        reader
            .observe_badges(db, badge(None), &backoff, START + 70.)
            .unwrap();
        assert!(dispatched(&mut reader, db, &st, START + 70.));
        start_read(&mut reader, START + 70.);
        reader
            .observe_badges(db, badge(Some(5)), &backoff, START + 80.)
            .unwrap();
        assert!(!dispatched(&mut reader, db, &st, START + 80.));
        // In normal polling, a single missing scan removes the badge and a visible badge
        // notifies every scan, even at the same count.
        record_read(db, GROUP, None, START + 80., "fixture").unwrap();
        reader
            .observe_badges(db, BTreeMap::new(), &BTreeSet::new(), START + 84.)
            .unwrap();
        assert!(!reader.scheduling.badges.contains_key(GROUP));
        reader
            .observe_badges(db, badge(Some(5)), &BTreeSet::new(), START + 88.)
            .unwrap();
        assert!(!reader.scheduling.tasks["read:fixture"].note.is_empty());
        start_read(&mut reader, START + 88.);
        reader
            .observe_badges(db, badge(Some(5)), &BTreeSet::new(), START + 92.)
            .unwrap();
        assert!(!reader.scheduling.tasks["read:fixture"].note.is_empty());
    }

    #[test]
    fn fs_read_053_failed_read_refreshes_only_the_observed_signature() {
        let (_dir, store, st, mut reader) = fixture();
        let db = store.connection();
        reader.set_read_view(GROUP, Some("last successful read".into()));
        reader.observe_view(GROUP, "first changed frame".into(), true, START, START + 4.);
        start_read(&mut reader, START + 10.);
        reader.remember_observed_view(GROUP, "frame at failed read".into());
        record_read(
            db,
            GROUP,
            Some(&Error::Viewport("合成视口错误".into())),
            START + 12.,
            "fixture",
        )
        .unwrap();

        // Returning to the same group after another window job should not re-notify this frame.
        for when in [START + 40., START + 44.] {
            reader.observe_view(GROUP, "frame at failed read".into(), true, when - 4., when);
            assert!(!dispatched(&mut reader, db, &st, when));
        }
        assert_eq!(
            reader.last_view.get(GROUP).map(String::as_str),
            Some("last successful read")
        );
        reader.observe_view(GROUP, "new message".into(), true, START + 44., START + 48.);
        assert!(!dispatched(&mut reader, db, &st, START + 48.));
        reader.observe_view(GROUP, "new message".into(), true, START + 48., START + 52.);
        assert!(dispatched(&mut reader, db, &st, START + 52.));
    }

    #[test]
    fn fs_read_053_new_signal_respects_minimum_interval_after_running() {
        for failure in [None, Some(Error::Viewport("合成视口错误".into()))] {
            let (_dir, store, st, mut reader) = fixture();
            let db = store.connection();
            start_read(&mut reader, START);
            record_read(db, GROUP, failure.as_ref(), START + 1., "fixture").unwrap();
            reader.notify(GROUP, "新角标", true, START + 2.);
            assert!(!dispatched(&mut reader, db, &st, START + 2.));
            assert!(!dispatched(&mut reader, db, &st, START + 9.9));
            assert!(dispatched(&mut reader, db, &st, START + 10.));
        }
    }

    #[test]
    fn fs_read_053_running_reader_dispatches_at_the_ack_budget() {
        let (_dir, store, mut st, _) = fixture();
        for (minutes, settle, expected) in [(15, 900, 60.), (18, 297, 663.), (15, 297, 483.)] {
            st.values["ack_deadline_minutes"] = json!(minutes);
            st.values["settle_seconds"] = json!(settle);
            assert_eq!(history::unconfirmed_budget(&st), expected);
        }
        let db = store.connection();
        put(
            db,
            &history::unconfirmed_key(GROUP),
            &json!({
                "since": START, "reads": 6, "last": START + 470., "searched": false
            }),
        )
        .unwrap();
        record_read(
            db,
            GROUP,
            Some(&Error::Viewport(history::UNCONFIRMED.into())),
            START + 480.,
            "fixture",
        )
        .unwrap();
        for signaled in [false, true] {
            let mut reader = Reader::default();
            start_read(&mut reader, START + 470.);
            if signaled {
                reader.notify(GROUP, "新角标", true, START + 482.9);
            }
            assert!(!dispatched(&mut reader, db, &st, START + 482.9));
            assert!(dispatched(&mut reader, db, &st, START + 483.));
        }
    }
}
