//! Check fixes marked 待验证 against what production recorded after their
//! release. Read-only. A fix without a recurrence is only called settled when
//! its scene really came up, so silence alone never closes a task.
use anyhow::{Context, Result, bail};
use chrono::{DateTime, FixedOffset};
use clap::Parser;
use regex::Regex;
use rusqlite::Connection;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "watch",
    about = "Compare pending fixes with read-only production records"
)]
struct Options {
    /// Production database, opened read-only
    #[arg(long)]
    db: PathBuf,
    #[arg(long, default_value = "tests/watch_signals.json")]
    signals: PathBuf,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Source {
    Events,
    CheckNotes,
    FirstMessages,
    Senders,
}

#[derive(Deserialize)]
struct Signal {
    task: String,
    title: String,
    /// Release time of the fix; absent until it is deployed.
    since: Option<String>,
    source: Source,
    /// The old fault happened again.
    fault: Option<String>,
    /// The situation the fix is for came up.
    scene: Option<String>,
}

#[derive(Debug, PartialEq)]
enum State {
    NotReleased,
    Recurred,
    Settled,
    NoScene,
    Quiet,
}
impl State {
    fn label(&self) -> &'static str {
        match self {
            Self::NotReleased => "未部署",
            Self::Recurred => "仍有复现",
            Self::Settled => "场景出现过且未复现，可关闭",
            Self::NoScene => "还没遇到这类场景",
            Self::Quiet => "未复现，无法自动判断是否遇到过场景",
        }
    }
}

struct Outcome {
    state: State,
    faults: usize,
    scenes: usize,
    latest: String,
}

fn records(db: &Connection, source: Source) -> Result<Vec<(String, String)>> {
    let sql = match source {
        Source::Events => "SELECT at,text FROM events",
        Source::CheckNotes => {
            "SELECT COALESCE(sent_at,created_at),check_note FROM questions WHERE check_note IS NOT NULL"
        }
        Source::FirstMessages => {
            "SELECT COALESCE(sent_at,created_at),json_extract(answer_messages,'$[0]') FROM questions \
             WHERE json_valid(answer_messages) AND json_extract(answer_messages,'$[0]') IS NOT NULL"
        }
        Source::Senders => {
            "SELECT seen_at,sender FROM messages WHERE role='student' AND sender IS NOT NULL"
        }
    };
    let mut query = db.prepare(sql)?;
    let rows = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn judge(signal: &Signal, rows: &[(String, String)]) -> Result<Outcome> {
    let Some(since) = &signal.since else {
        return Ok(Outcome {
            state: State::NotReleased,
            faults: 0,
            scenes: 0,
            latest: String::new(),
        });
    };
    let since = DateTime::parse_from_rfc3339(since)
        .with_context(|| format!("{} 的部署时间无效", signal.task))?;
    let compile = |p: &Option<String>| {
        p.as_deref()
            .map(|p| Regex::new(p).with_context(|| format!("{} 的信号无效", signal.task)))
            .transpose()
    };
    let (fault, scene) = (compile(&signal.fault)?, compile(&signal.scene)?);
    let (mut faults, mut scenes, mut latest) = (0, 0, None::<DateTime<FixedOffset>>);
    for (at, text) in rows {
        let Ok(at) = DateTime::parse_from_rfc3339(at) else {
            continue;
        };
        if at < since {
            continue;
        }
        if fault.as_ref().is_some_and(|r| r.is_match(text)) {
            faults += 1;
            latest = latest.max(Some(at));
        }
        scenes += usize::from(scene.as_ref().is_some_and(|r| r.is_match(text)));
    }
    let state = match (&scene, faults, scenes) {
        (_, 1.., _) => State::Recurred,
        (Some(_), 0, 0) => State::NoScene,
        (Some(_), 0, _) => State::Settled,
        (None, 0, _) => State::Quiet,
    };
    Ok(Outcome {
        state,
        faults,
        scenes,
        latest: latest.map_or(String::new(), |t| t.format("%m-%d %H:%M").to_string()),
    })
}

fn load(path: &Path) -> Result<Vec<Signal>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let signals: Vec<Signal> = serde_json::from_str(&text)?;
    if let Some(s) = signals
        .iter()
        .find(|s| s.fault.is_none() && s.scene.is_none())
    {
        bail!("{} 没有写任何信号", s.task);
    }
    Ok(signals)
}

pub fn run(args: &[String]) -> Result<i32> {
    let o = match Options::try_parse_from(
        std::iter::once("watch").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(err) => {
            let code = err.exit_code();
            err.print()?;
            return Ok(code);
        }
    };
    let signals = load(&o.signals)?;
    let db = crate::metrics::open_readonly(&o.db)?;
    let oldest: Option<String> = db.query_row("SELECT MIN(at) FROM events", [], |r| r.get(0))?;
    println!("事件记录最早到 {}\n", oldest.as_deref().unwrap_or("无"));
    println!(
        "| 任务 | 内容 | 结论 | 复现 | 场景 | 最近复现 |\n| --- | --- | --- | ---: | ---: | --- |"
    );
    for s in &signals {
        let r = judge(s, &records(&db, s.source)?)?;
        println!(
            "| {} | {} | {} | {} | {} | {} |",
            s.task,
            s.title,
            r.state.label(),
            r.faults,
            r.scenes,
            r.latest
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(since: Option<&str>, fault: Option<&str>, scene: Option<&str>) -> Signal {
        Signal {
            task: "AA-000".into(),
            title: "合成".into(),
            since: since.map(str::to_owned),
            source: Source::Events,
            fault: fault.map(str::to_owned),
            scene: scene.map(str::to_owned),
        }
    }

    #[test]
    fn silence_is_not_proof_and_old_faults_do_not_count() {
        let rows = [
            ("2026-01-01T10:00:00+09:00", "发送出错：未确认"),
            ("2026-01-02T10:00:00+09:00", "群底有撤回提示"),
        ]
        .map(|(a, t)| (a.to_owned(), t.to_owned()));
        let released = Some("2026-01-01T12:00:00+09:00");
        let state = |since, fault, scene| judge(&signal(since, fault, scene), &rows).unwrap().state;
        assert_eq!(state(None, Some("未确认"), None), State::NotReleased);
        assert_eq!(state(released, Some("未确认"), None), State::Quiet);
        assert_eq!(
            state(released, Some("未确认"), Some("转发")),
            State::NoScene
        );
        assert_eq!(
            state(released, Some("未确认"), Some("撤回提示")),
            State::Settled
        );
        let earlier = Some("2026-01-01T01:00:00+00:00");
        let again = judge(&signal(earlier, Some("未确认"), Some("撤回提示")), &rows).unwrap();
        assert_eq!((again.state, again.faults), (State::Recurred, 1));
    }

    #[test]
    fn every_registered_signal_is_valid() {
        let signals = load(&crate::common::root().join("tests/watch_signals.json")).unwrap();
        for s in &signals {
            judge(s, &[]).unwrap();
        }
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE events(at TEXT,text TEXT);
             CREATE TABLE messages(seen_at TEXT,sender TEXT,role TEXT);
             CREATE TABLE questions(created_at TEXT,sent_at TEXT,check_note TEXT,answer_messages TEXT);
             INSERT INTO questions VALUES('2026-01-01T10:00:00+09:00',NULL,'讲解与汇总相符：12A','[\"＠同学甲 第一段\",\"第二段\"]');",
        )
        .unwrap();
        let first = records(&db, Source::FirstMessages).unwrap();
        assert_eq!(first[0].1, "＠同学甲 第一段");
        assert_eq!(records(&db, Source::CheckNotes).unwrap().len(), 1);
        for source in [Source::Events, Source::Senders] {
            assert!(records(&db, source).unwrap().is_empty());
        }
    }
}
