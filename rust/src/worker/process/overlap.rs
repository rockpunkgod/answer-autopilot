use super::*;
use crate::intake::one_extra_character;
use rusqlite::Transaction;
use std::collections::BTreeSet;

// Two hours covers a resend during the current answer cycle without joining
// exercises from different days just because the student reused a worksheet.
const WINDOW_SECONDS: i64 = 2 * 3600;

fn pages(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<BTreeSet<String>> {
    tx.prepare_cached(
        "SELECT DISTINCT CASE WHEN k.key IS NULL THEN COALESCE(m.image_path,'') ELSE '' END
         FROM messages m LEFT JOIN kv k ON k.key='unverified_original:'||m.id
         WHERE m.question_id=? AND m.kind='image'",
    )?
    .query_map([id], |r| r.get(0))?
    .collect()
}

fn student_words(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<BTreeSet<String>> {
    let mut query = tx.prepare_cached("SELECT text FROM messages WHERE question_id=? AND role='student' AND kind='text' AND text IS NOT NULL")?;
    let mut words = BTreeSet::new();
    for text in query.query_map([id], |r| r.get::<_, String>(0))? {
        let text = text?;
        if !text.trim().is_empty() {
            words.insert(text.trim().to_owned());
        }
    }
    Ok(words)
}

fn ignore(tx: &Transaction<'_>, row: &Value, target: i64) -> WorkResult<bool> {
    let id = qid(row)?;
    if !student_words(tx, id)?.is_subset(&student_words(tx, target)?) {
        return Ok(false);
    }
    let reason = format!("并入 #{target}");
    let changed = tx.execute(
        "UPDATE questions SET status='IGNORED',reason=?1 WHERE id=?2 AND status=?3
         AND updated_at IS ?4 AND sent_segments=0 AND NOT EXISTS (
             SELECT 1 FROM kv WHERE key='delivery_pending:'||?2 AND
             CASE WHEN json_valid(value) THEN json_extract(value,'$.kind') IS NOT 'ack' ELSE 1 END)",
        params![reason, id, s(&row["status"]), row["updated_at"].as_f64()],
    )?;
    if changed != 0 {
        event(
            tx,
            &iso(),
            "INFO",
            &format!("同图重复单 #{id} {reason}"),
            row,
        )?;
    }
    Ok(changed != 0)
}

fn covers(source: &BTreeSet<String>, id: i64, other: &BTreeSet<String>, other_id: i64) -> bool {
    !source.is_empty()
        && !source.contains("")
        && source.is_subset(other)
        && (other_id > id || other.iter().filter(|p| !p.is_empty()).count() > source.len())
}

pub(super) fn skip_publication(tx: &Transaction<'_>, row: &Value) -> WorkResult<bool> {
    let id = qid(row)?;
    if row["sent_segments"].as_i64().unwrap_or(0) > 0
        || kv(tx, &format!("delivery_pending:{id}"))?.is_some_and(|p| p["kind"] != "ack")
    {
        return Ok(false);
    }
    let own = pages(tx, id)?;
    if own.is_empty() {
        return Ok(false);
    }
    let student = s(&row["student"]);
    let candidates = rows(
        tx,
        "SELECT id,group_name,student,status,updated_at FROM questions
         WHERE group_name=? AND id<>? AND status IN
           ('COLLECTING','READY','NEEDS_CONTEXT','CLASSIFYING','CLASSIFIED','ANSWERING','ANSWERED','SENDING')
           AND abs(unixepoch(created_at)-unixepoch(?))<=? ORDER BY id DESC",
        params![
            s(&row["group_name"]),
            id,
            s(&row["created_at"]),
            WINDOW_SECONDS
        ],
    )?;
    let mut already_waiting = Vec::new();
    for other in candidates {
        let name = s(&other["student"]);
        if student != name && !one_extra_character(student, name) {
            continue;
        }
        let other_id = qid(&other)?;
        let theirs = pages(tx, other_id)?;
        if covers(&own, id, &theirs, other_id) && ignore(tx, row, other_id)? {
            return Ok(true);
        }
        // A resend may have enlarged this ticket after the smaller answer was
        // generated. It is still safe to withdraw that answer while it waits.
        if other["status"] == "ANSWERED" && covers(&theirs, other_id, &own, id) {
            already_waiting.push(other);
        }
    }
    for other in already_waiting {
        ignore(tx, &other, id)?;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_ticket_048_duplicate_photos() {
        for case in [
            "resend",
            "already waiting",
            "same photos newer",
            "extra context",
            "other pages",
            "other student",
            "other group",
            "next day",
            "ignored",
            "sent followup",
            "own question",
            "same question",
            "waiting own question",
            "missing page",
            "both missing a page",
            "no photos",
            "sent part",
            "pending part",
            "pending ack",
        ] {
            let mut store = Store::open(Path::new(":memory:")).unwrap();
            let tx = store.connection_mut().transaction().unwrap();
            let time = "2026-01-02T10:00:00+09:00";
            for (id, name, status) in [(1, "甲", "COLLECTING"), (2, "甲Q", "ANSWERING")] {
                let name = if case == "same photos newer" {
                    "甲"
                } else if case == "other student" && id == 2 {
                    "乙"
                } else {
                    name
                };
                let group = if case == "other group" && id == 2 {
                    "合成乙群"
                } else {
                    "合成甲群"
                };
                let at = if case == "next day" && id == 2 {
                    "2026-01-03T10:00:00+09:00"
                } else {
                    time
                };
                let status = if case == "ignored" && id == 1 {
                    "IGNORED"
                } else if case == "sent followup" && id == 1 {
                    "SENT"
                } else {
                    status
                };
                tx.execute("INSERT INTO questions(id,student,group_name,created_at,status,updated_at) VALUES(?,?,?,?,?,12)",
                           params![id,name,group,at,status]).unwrap();
            }
            let add = |id, path: Option<&str>| {
                tx.execute("INSERT INTO messages(group_name,question_id,role,kind,image_path) VALUES('合成甲群',?,'student','image',?)",
                    params![id,path]).unwrap();
            };
            add(1, Some("exercise"));
            if case != "same photos newer" {
                add(1, Some("passage"));
            }
            if case != "no photos" {
                add(
                    2,
                    Some(if case == "other pages" {
                        "different"
                    } else {
                        "exercise"
                    }),
                );
            }
            if case == "missing page" {
                add(2, None);
            }
            if case == "both missing a page" {
                add(2, Some(""));
                add(1, Some(""));
                add(1, Some("diagram"));
            }
            if matches!(
                case,
                "own question" | "same question" | "waiting own question"
            ) {
                tx.execute("INSERT INTO messages(group_name,question_id,role,kind,text) VALUES('合成甲群',2,'student','text','  末段的比较对象是谁？　')",[]).unwrap();
                if case == "same question" {
                    tx.execute("INSERT INTO messages(group_name,question_id,role,kind,text) VALUES('合成甲群',1,'student','text','末段的比较对象是谁？')",[]).unwrap();
                }
            }
            if case == "extra context" {
                tx.execute(
                    "INSERT INTO messages(group_name,question_id,role,kind,image_path)
                    VALUES('合成甲群',2,'context','image','another page')",
                    [],
                )
                .unwrap();
            }
            if case == "sent part" {
                tx.execute("UPDATE questions SET sent_segments=1 WHERE id=2", [])
                    .unwrap();
            }
            if matches!(case, "pending part" | "pending ack") {
                put(
                    &tx,
                    "delivery_pending:2",
                    &json!({"kind":if case=="pending ack" {"ack"} else {"answer"},"index":0}),
                )
                .unwrap();
            }
            let (current, smaller, target) = if matches!(
                case,
                "already waiting" | "waiting own question"
            ) {
                tx.execute("UPDATE questions SET status=CASE id WHEN 1 THEN 'ANSWERING' ELSE 'ANSWERED' END",[]).unwrap();
                (1, 2, 1)
            } else if case == "same photos newer" {
                tx.execute("UPDATE questions SET status='ANSWERING' WHERE id=1", [])
                    .unwrap();
                (1, 1, 2)
            } else {
                (2, 2, 1)
            };
            let row = rows(&tx, "SELECT * FROM questions WHERE id=?", [current])
                .unwrap()
                .pop()
                .unwrap();
            let skip = skip_publication(&tx, &row).unwrap();
            let state = rows(
                &tx,
                "SELECT status,reason,sent_segments FROM questions WHERE id=?",
                [smaller],
            )
            .unwrap()
            .pop()
            .unwrap();
            let merged = matches!(
                case,
                "resend"
                    | "already waiting"
                    | "same photos newer"
                    | "pending ack"
                    | "same question"
            );
            assert_eq!(state["status"] == "IGNORED", merged, "{case}");
            if merged {
                assert_eq!(state["reason"], format!("并入 #{target}"));
            }
            assert_eq!(
                skip,
                matches!(
                    case,
                    "resend" | "same photos newer" | "pending ack" | "same question"
                ),
                "{case}"
            );
            let events: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE question_id=? AND level='INFO'",
                    [smaller],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(events, i64::from(merged), "{case}");
            if case == "sent part" {
                assert_eq!(state["sent_segments"], 1);
            }
            if case == "pending part" {
                assert_eq!(
                    kv(&tx, "delivery_pending:2").unwrap().unwrap()["kind"],
                    "answer"
                );
            }
        }
    }
}
