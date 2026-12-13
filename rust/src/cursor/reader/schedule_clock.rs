//! Preserve elapsed read intervals when the wall clock moves backwards.
//! Chat timestamps and delivery deadlines always stay in their original clock.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Adjustment {
    at: f64,
    shift: f64,
    retry: f64,
}

impl Adjustment {
    fn apply(
        self,
        db: &Connection,
        group: &mut Value,
        now: f64,
        active: Option<&Value>,
    ) -> Result<()> {
        let name = s(group, "name");
        context::bound_retries(db, name, now, self.at, self.shift, active)?;
        let retry = group["retry_at"].as_f64().unwrap_or_default();
        if retry <= now || retry != self.retry {
            return Ok(());
        }
        let count = ledger::kv(db, &format!("viewport_retries:{name}"))?
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
            .or_else(|| group["error_count"].as_u64().filter(|&n| n > 0));
        if let Some(n) = count {
            // A new worker cannot measure the old elapsed time. Anchor one
            // original delay to first observation, including across restarts.
            let due = (retry + self.shift).min(self.at + retry_delay(n)).max(0.);
            if due < retry
                && db.execute(
                    "UPDATE groups SET retry_at=? WHERE name=? AND retry_at=?",
                    params![due, name, retry],
                )? == 1
            {
                group["retry_at"] = json!(due);
            }
        }
        Ok(())
    }
}

impl Schedule {
    // Rebase earlier work before recording a new retry. The active lookup
    // still needs its original next_try_at for its conditional update.
    pub(in crate::cursor::reader) fn before_context_retry(
        &mut self,
        db: &Connection,
        st: &Settings,
        q: &Value,
    ) -> Result<f64> {
        let now = epoch();
        self.sync_before_result(db, st, now, Instant::now(), Some(q))?;
        Ok(now)
    }

    pub(in crate::cursor::reader) fn sync_clock(
        &mut self,
        db: &Connection,
        st: &Settings,
        now: f64,
        tick: Instant,
    ) -> Result<()> {
        self.sync_before_result(db, st, now, tick, None)
    }

    pub(in crate::cursor::reader) fn sync_before_result(
        &mut self,
        db: &Connection,
        st: &Settings,
        now: f64,
        tick: Instant,
        active: Option<&Value>,
    ) -> Result<()> {
        let correction = self.clock.map(|(wall, prior)| {
            (now - wall) - tick.saturating_duration_since(prior).as_secs_f64()
        });
        // Ignore clock sampling jitter. The normal path takes no database locks.
        if correction.is_none_or(|delta| delta < -1.) {
            let shift = correction.unwrap_or(0.);
            let tx = db.unchecked_transaction()?;
            let configured = st.values["groups"].as_array();
            let mut pending = BTreeMap::new();
            for mut group in rows(
                &tx,
                "SELECT name,enabled,retry_at,error_count FROM groups",
                [],
            )? {
                let name = s(&group, "name");
                let retry = group["retry_at"].as_f64().unwrap_or_default();
                let mut adjustment = Adjustment {
                    at: now,
                    shift,
                    retry,
                };
                if let Some(previous) = self.deferred.get(name).filter(|a| a.retry == retry) {
                    adjustment.at = previous.at + shift;
                    adjustment.shift += previous.shift;
                }
                if crate::duty::group_on(st, &group)
                    && configured.is_some_and(|names| names.contains(&group["name"]))
                {
                    adjustment.apply(&tx, &mut group, now, active)?;
                } else {
                    pending.insert(name.to_owned(), adjustment);
                }
            }
            tx.commit()?;
            self.deferred = pending;
            if shift < 0. {
                self.translate(shift);
            }
        }
        self.clock = Some((now, tick));
        Ok(())
    }

    // Leave inactive groups untouched until they become eligible, including
    // groups temporarily hidden by test mode in a running worker.
    pub(super) fn resume_groups(
        &mut self,
        db: &Connection,
        st: &Settings,
        groups: &mut [Value],
        now: f64,
    ) -> Result<()> {
        if self.deferred.is_empty() {
            return Ok(());
        }
        for group in groups {
            if !crate::duty::group_on(st, group) {
                continue;
            }
            if let Some(adjustment) = self.deferred.get(s(group, "name")).copied() {
                let tx = db.unchecked_transaction()?;
                adjustment.apply(&tx, group, now, None)?;
                tx.commit()?;
                self.deferred.remove(s(group, "name"));
            }
        }
        Ok(())
    }

    pub(super) fn recently_sent(&self, group: &str, tick: Instant) -> bool {
        self.sent_at.get(group).is_some_and(|&sent| {
            tick.saturating_duration_since(sent).as_secs_f64() < MIN_READ_INTERVAL
        })
    }

    fn translate(&mut self, shift: f64) {
        let adjust = |time: &mut f64| {
            if *time > 0. {
                *time += shift;
            }
        };
        adjust(&mut self.last_scan);
        if let Some(since) = &mut self.client_ready_since {
            adjust(since);
        }
        for task in self.tasks.values_mut() {
            adjust(&mut task.last_run);
            adjust(&mut task.release);
            adjust(&mut task.ready_since);
            adjust(&mut task.notified_at);
            task.candidate_view = None;
        }
    }
}
