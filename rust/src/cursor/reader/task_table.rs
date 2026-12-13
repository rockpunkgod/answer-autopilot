use super::*;
impl Reader {
    pub fn table(
        &self,
        db: &Connection,
        st: &Settings,
        when: f64,
        ready: &[ReadJob],
    ) -> Result<(Vec<Value>, f64)> {
        let mut result = vec![];
        let mut deadline = self.scheduling.last_scan + 4.;
        let groups = rows(
            db,
            "SELECT name,enabled,retry_at FROM groups ORDER BY name",
            [],
        )?;
        for g in groups {
            let name = s(&g, "name");
            if !st.values["groups"]
                .as_array()
                .is_some_and(|gs| gs.iter().any(|n| n == name))
            {
                continue;
            }
            let key = format!("read:{name}");
            let task = self.scheduling.tasks.get(&key);
            let active = ready.iter().find(|j| j.name == key);
            let count = task.map_or(0, |t| t.runs);
            let last = task.map_or(0., |t| t.last_run);
            let calibrate = ledger::kv(db, &format!("calibrate:{name}"))?.is_some();
            let (state, wake, note) = if !crate::duty::group_on(st, &g) {
                (
                    "SUSPENDED",
                    0.,
                    if truthy(&g["enabled"]) {
                        "测试模式：只开测试群"
                    } else {
                        "群已关闭"
                    },
                )
            } else if active.is_some() {
                (
                    "READY",
                    when,
                    if calibrate {
                        "人工校准已读位置：当前画面都算已读"
                    } else {
                        task.map(|t| t.note.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("定时读取")
                    },
                )
            } else {
                let retry = g["retry_at"].as_f64().unwrap_or(0.);
                let wake = task.map_or(retry, |t| t.wake);
                let why = if let Some(t) = task.filter(|t| !t.note.is_empty() && wake < retry) {
                    t.note.as_str()
                } else if retry > when {
                    "读取失败，退避中"
                } else {
                    "定时读取"
                };
                ("BLOCKED", wake, why)
            };
            if wake > when {
                deadline = deadline.min(wake)
            }
            let mut note = note.to_string();
            if active.is_some_and(|j| j.priority == 3)
                && task.is_some_and(|t| {
                    t.ready_since > 0. && when - t.ready_since > 30. && t.notice != Notice::Urgent
                })
                && !calibrate
            {
                note = format!(
                    "{note}（已等 {} 秒，提升优先级）",
                    (when - task.unwrap().ready_since).round_ties_even() as i64
                )
            }
            let wait = if state == "BLOCKED" && wake > 0. {
                Some((wake - when).round_ties_even().max(0.) as i64)
            } else {
                None
            };
            result.push(json!({"name":key,"kind":"read","group":name,"state":state,"priority":active.map_or(1,|j|j.priority),"wait":wait,"last_run":last,"runs":count,"note":note}));
        }
        let job = ready.iter().find(|j| j.kind == "context");
        let t = self.scheduling.tasks.get("context");
        let retry = t.map(|t| t.wake).filter(|&wake| wake > when);
        if let Some(wake) = retry {
            deadline = deadline.min(wake);
        }
        let mut note = job
            .map(|j| format!("#{} {} 缺题面", j.question["id"], s(&j.question, "student")))
            .or_else(|| t.filter(|t| !t.note.is_empty()).map(|t| t.note.clone()))
            .unwrap_or_else(|| "没有缺题面的题".into());
        if job.is_some_and(|j| j.priority > 2)
            && let Some(t) = t
        {
            note = format!(
                "{note}（已等 {} 秒，提升优先级）",
                (when - t.ready_since).round_ties_even() as i64
            )
        }
        result.push(json!({"name":"context","kind":"context","group":job.map(|j|&j.group),"state":if job.is_some(){"READY"}else{"BLOCKED"},"priority":job.map_or(2,|j|j.priority),"wait":retry.map(|at| (at-when).round_ties_even() as i64),"last_run":t.map_or(0.,|t|t.last_run),"runs":t.map_or(0,|t|t.runs),"note":note}));
        Ok((result, (deadline - when).clamp(0.3, 4.)))
    }
}
