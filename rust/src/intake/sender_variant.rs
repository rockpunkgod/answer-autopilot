use rusqlite::{OptionalExtension, Result, Transaction, params};

pub(crate) fn one_extra_character(first: &str, second: &str) -> bool {
    let (short, long) = if first.len() < second.len() {
        (first, second)
    } else {
        (second, first)
    };
    if short.trim().is_empty() || short.len() == long.len() {
        return false;
    }
    let mut rest = long.chars();
    for (offset, ch) in short.char_indices() {
        if rest.next() != Some(ch) {
            return rest.as_str() == &short[offset..];
        }
    }
    rest.count() == 1
}

pub(super) fn collecting_ticket(
    tx: &Transaction<'_>,
    group: &str,
    sender: &str,
    at: &str,
) -> Result<Option<i64>> {
    // All bubbles from one reader pass share seen_at. Inspect the last group row
    // before filtering by sender or ticket, so an intervening bubble breaks the match.
    // Recalled duplicates and off-screen attachments do not interrupt two adjacent bubbles.
    let previous: Option<(i64, String)> = tx
        .prepare_cached(
            "SELECT q.id,q.student FROM (
             SELECT sender,side,role,seen_at,question_id FROM screen_messages
             WHERE group_name=?1 AND (role IS NOT 'recalled' OR seen_at IS NOT ?3)
             ORDER BY id DESC LIMIT 1
         ) m JOIN questions q ON q.id=m.question_id
         WHERE m.side='left' AND m.role='student' AND m.seen_at=?3 AND ?3<>''
           AND q.group_name=?1 AND q.status='COLLECTING' AND q.student<>?2
           AND m.sender IN (q.student,?2)",
        )?
        .query_row(params![group, sender, at], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((id, owner)) = previous else {
        return Ok(None);
    };
    if !one_extra_character(sender, &owner) {
        return Ok(None);
    }
    // A screen containing both spellings can itself be an OCR split. An
    // independent screen contributes at most one occurrence of the rare name.
    // Keep the usual message count for the common name on independent screens.
    let (incoming, existing) = tx.query_row(
        "SELECT COALESCE(SUM(n) FILTER (WHERE name=?2),0), COUNT(*) FILTER (WHERE name=?2),
                COALESCE(SUM(n) FILTER (WHERE name=?3),0), COUNT(*) FILTER (WHERE name=?3)
         FROM (SELECT MIN(sender) AS name,COUNT(*) AS n FROM screen_messages
               WHERE group_name=?1 AND side='left' AND role='student'
                 AND sender IN (?2,?3) AND seen_at<>?4 AND seen_at<>''
               GROUP BY seen_at HAVING MIN(sender)=MAX(sender))",
        params![group, sender, owner, at],
        |r| {
            Ok((
                (r.get::<_, i64>(0)?, r.get::<_, i64>(1)?),
                (r.get::<_, i64>(2)?, r.get::<_, i64>(3)?),
            ))
        },
    )?;
    let (common, rare) = if incoming.0 > existing.0 {
        (incoming, existing)
    } else {
        (existing, incoming)
    };
    if common.0 == rare.0 || rare.1 > 2 || common.0 < 3 * rare.1.max(1) {
        return Ok(None);
    }
    // An exact, independently opened ticket owns its student's next upload,
    // even if a similarly named student spoke immediately before them.
    // Two separate requests can share a timestamp. A real pending answer
    // or a third student in the same read rules out the old split heuristic.
    let independent: bool = tx.query_row(
        "SELECT COUNT(*) FILTER (WHERE student=?2 AND status IN
             ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING'))>0
           OR COUNT(DISTINCT student) FILTER (WHERE status IN ('ANSWERED','SENDING','SENT','HUMAN')
                OR sent_segments>0 OR COALESCE(answer,'')<>'')=2
         FROM questions q
         WHERE group_name=?1 AND student IN (?2,?3)
           AND (q.created_at=?4 OR (q.student=?2 AND q.status IN
               ('COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','SENDING'))
             OR (q.student=?2 AND q.status='ANSWERED' AND (
                 COALESCE(q.answer,'')<>'' OR COALESCE(q.answer_messages,'')<>''
                 OR EXISTS (SELECT 1 FROM screen_messages m WHERE m.group_name=?1
                    AND m.seen_at=q.created_at AND m.side='left' AND m.role='student'
                    AND m.sender NOT IN (?2,?3,'') )))
             OR NOT EXISTS (SELECT 1 FROM questions twin WHERE twin.group_name=?1 AND twin.id<>?5
               AND twin.student IN (?2,?3) AND twin.student<>q.student
               AND twin.created_at=q.created_at AND q.created_at<>''))",
        params![group, sender, owner, at, id],
        |row| row.get(0),
    )?;
    Ok((!independent).then_some(id))
}
