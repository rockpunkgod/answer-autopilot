use super::*;
use crate::intake::recollect;
use std::collections::BTreeSet;
fn reviewable(row: &Value) -> bool {
    matches!(
        s(&row["status"]),
        "READY" | "CLASSIFYING" | "NEEDS_CONTEXT" | "CLASSIFIED" | "ANSWERING" | "ANSWERED"
    )
}
pub fn supplement(store: &mut Store, id: i64, model: &impl LocalModel) -> WorkResult<()> {
    let key = format!("review:{id}");
    let (texts, revision) = {
        let tx = store
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let texts = kv(&tx, &key)?.unwrap_or_default();
        let row = rows(
            &tx,
            "SELECT status,updated_at FROM questions WHERE id=?",
            [id],
        )?
        .pop();
        if !truthy(&texts) || row.as_ref().is_none_or(|r| !reviewable(r)) {
            tx.execute("DELETE FROM kv WHERE key=?", [&key])?;
            tx.commit()?;
            return Ok(());
        }
        let revision = row.unwrap()["updated_at"].clone();
        tx.commit()?;
        (texts, revision)
    };
    let words = items(&texts);
    let q = json!({"parts":words.iter().map(|w|json!({"kind":"text","text":w,"role":"student"})).collect::<Vec<_>>()});
    let result =
        local_intent::reading::read_request(&q, model, &Value::Null, &BTreeSet::new(), None)
            .ok()
            .filter(truthy);
    let mut ack = result.as_ref().map_or_else(
        || words.iter().all(|w| bare_ack(s(w))),
        |r| truthy(&r["ack_only"]),
    );
    let tx = store
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if kv(&tx, &key)?.as_ref() != Some(&texts) {
        return Ok(());
    }
    if let Some(row) = rows(
        &tx,
        "SELECT id,status,updated_at,student,group_name FROM questions WHERE id=?",
        [id],
    )?
    .pop()
        && reviewable(&row)
        && row["updated_at"] == revision
    {
        let group = s(&row["group_name"]);
        let student = s(&row["student"]);
        if ack && let [word] = words {
            // The review queue stores only text. Read the quote from the student's bubble.
            let parts = rows(&tx, "SELECT text,quote FROM messages
                WHERE question_id=? AND role='student' AND kind='text' AND text=? ORDER BY id DESC LIMIT 1",
                params![id, s(word)])?;
            ack = !parts.first().is_some_and(|p| requested_material::student_pointer(p, student));
        }
        let at = iso();
        if ack {
            let said = joined(words.iter().map(s), 16);
            let method = if result.is_some() {
                "本地模型"
            } else {
                "规则"
            };
            event(
                &tx,
                &at,
                "INFO",
                &format!("{group}：{student} 又回了“{said}”，{method}判断只是回应，这道题照常"),
                &row,
            )?;
        } else {
            recollect(&tx, id, s(&row["status"]), group, student, now(), &at)?;
        }
    }
    tx.execute("DELETE FROM kv WHERE key=?", [&key])?;
    tx.commit()?;
    Ok(())
}
