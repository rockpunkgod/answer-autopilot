//! Grading uses a fraction of the original answer clock. Delayed photos
//! get the same bounded phase, without resetting the clock on a retry.
use super::*;
use crate::cursor::ledger::event_timestamp_value;

const UNTIL: &str = "_grading_until";

pub(in crate::worker) fn annotate(
    input: &mut Value,
    since: f64,
    minutes: f64,
    revision: f64,
) -> f64 {
    let budget = minutes * 60. * 0.2;
    let initial = since + budget;
    // Keep at least one full phase for planning, answering and delivery.
    let latest = since + 4. * budget;
    let mut finish = initial;
    let id = input["id"].as_i64();
    for page in input["image_catalog"].as_array_mut().into_iter().flatten() {
        let seen = event_timestamp_value(&page["seen_at"]).filter(|t| {
            id.is_some()
                && page["question_id"].as_i64() == id
                && page["role"] == "student"
                && page["kind"] == "image"
                && *t > since
                && *t <= revision + 1.
        });
        let end = seen.map_or(initial, |at| (at + budget).min(latest));
        page[UNTIL] = end.into();
        finish = finish.max(end);
    }
    finish
}

pub(super) fn for_page(page: &Value, stop: f64) -> f64 {
    page[UNTIL].as_f64().unwrap_or(stop).min(stop)
}

const RETRY_AT: &str = "retry_at";

pub(super) fn deferred(old: &Value, page: &Value, at: f64, model: &str) -> Option<Value> {
    if old["status"] != "FAILED"
        || !truthy(&old["retryable"])
        || old["message_id"] != page["id"]
        || old[RETRY_AT]
            .as_f64()
            .is_none_or(|t| t <= at || t > at + 1801.)
    {
        return None;
    }
    // A changed file or a changed model gets its own first attempt.
    if old["source_key"].is_string() {
        let digest = checked_papers::page_digest(page);
        if digest.is_empty()
            || old["source_key"] != answer_vision::grade_page::source_key(&digest, model)
            || page["_grade_sha256"].as_str().is_some_and(|v| v != digest)
        {
            return None;
        }
    } else if old["error"] != "GRADE_SOURCE_CHANGED" {
        return None;
    }
    let mut copy = old.clone();
    copy["image"] = page["image_number"].clone();
    Some(copy)
}

// Stamp the failure in the worker that observed it. Other images can take
// minutes to finish. Waiting for them must count toward this page's backoff.
pub(super) fn mark_retry(row: &mut Value, at: f64) -> Option<f64> {
    if !truthy(&row["retryable"]) || truthy(&row["retry_budget_expired"]) {
        return None;
    }
    let attempt = row["attempt"].as_u64()?;
    let due = row[RETRY_AT].as_f64().unwrap_or_else(|| {
        let due = at + (30_u64 * (1 << attempt.min(6))).min(1800) as f64;
        row[RETRY_AT] = due.into();
        due
    });
    Some(due)
}

pub(super) fn fit(
    records: &mut [Value],
    photos: &[&Value],
    deadline: Option<f64>,
    at: f64,
) -> (Option<u64>, bool) {
    let mut retry = None;
    let mut expired = false;
    for row in records.iter_mut() {
        let Some(due) = mark_retry(row, at) else {
            continue;
        };
        let delay = (due - at).ceil().max(1.) as u64;
        if let Some(stop) = deadline {
            let end = photos
                .iter()
                .find(|p| p["id"] == row["message_id"] && p["image_number"] == row["image"])
                .map_or(stop, |p| for_page(p, stop));
            if at + delay as f64 >= end {
                expired = true;
                continue;
            }
        }
        retry = Some(retry.map_or(delay, |d: u64| d.min(delay)));
    }
    (retry, expired)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fs_ticket_098_late_page_keeps_its_fixed_retry_window() {
        let photo = |id, t| json!({"id":id,"image_number":id,"question_id":7,"kind":"image","role":"student","seen_at":t});
        let mut input = json!({"id":7,"image_catalog":[photo(1,1000),photo(2,1020),photo(3,1512)]});
        for _ in 0..2 {
            let end = annotate(&mut input, 1000., 60., 1512.);
            assert_eq!(end, 2232.);
            let pages: Vec<_> = items(&input["image_catalog"]).iter().collect();
            assert_eq!(for_page(pages[0], end), 1720.);
            assert_eq!(for_page(pages[1], end), 1740.);
            let mut results = vec![
                json!({"image":1,"message_id":1,"status":"GRADED","reused":true}),
                json!({"image":2,"message_id":2,"status":"GRADED","reused":true}),
                json!({"image":3,"message_id":3,"status":"FAILED","retryable":true,"attempt":1}),
            ];
            assert_eq!(
                fit(&mut results, &pages, Some(end), 1950.),
                (Some(60), false)
            );
            results[2].as_object_mut().unwrap().remove(RETRY_AT);
            assert_eq!(fit(&mut results, &pages, Some(end), 2172.), (None, true));
            results[0] =
                json!({"image":1,"message_id":1,"status":"FAILED","retryable":true,"attempt":3});
            results[2].as_object_mut().unwrap().remove(RETRY_AT);
            assert_eq!(
                fit(&mut results, &pages, Some(end), 1700.),
                (Some(60), true)
            );
            results[2] = json!({"image":3,"message_id":3,"status":"GRADED"});
            assert_eq!(fit(&mut results, &pages, Some(end), 2010.), (None, true));
        }
        input["image_catalog"][2] = photo(3, 4440);
        assert_eq!(annotate(&mut input, 1000., 60., 4440.), 3880.);
        assert_eq!(annotate(&mut input, 1000., 60., 1530.), 1740.);
        input["image_catalog"][2]["role"] = "context".into();
        assert_eq!(annotate(&mut input, 1000., 60., 4440.), 1740.);
        input["image_catalog"][2]["role"] = "student".into();
        input["image_catalog"][2]["question_id"] = 2.into();
        assert_eq!(annotate(&mut input, 1000., 60., 4440.), 1740.);
        assert_eq!(annotate(&mut input, 5000., 60., 5000.), 5720.);
    }

    #[test]
    fn fs_ticket_099_each_failed_page_wakes_only_at_its_own_backoff() {
        let p1 = json!({"id":1,"image_number":1,"_grading_until":1720.});
        let p2 = json!({"id":2,"image_number":2,"_grading_until":2020.});
        let photos = [&p1, &p2];
        let failed = |n, attempt| json!({"status":"FAILED","message_id":n,"image":n,"error":"GRADE_SOURCE_CHANGED","attempt":attempt,"retryable":true});
        let mut lagged = [failed(1, 1), json!({"status":"GRADED"})];
        assert_eq!(mark_retry(&mut lagged[0], 1600.), Some(1660.));
        assert_eq!(
            fit(&mut lagged, &photos, Some(2020.), 1680.),
            (Some(1), false)
        );
        let mut rows = [failed(1, 1), failed(2, 2)];
        assert_eq!(
            fit(&mut rows, &photos, Some(2020.), 1640.),
            (Some(60), false)
        );
        assert!(deferred(&rows[0], &p1, 1700., "model").is_none());
        let mut moved = p2.clone();
        moved["image_number"] = 5.into();
        let copy = deferred(&rows[1], &moved, 1700., "model").unwrap();
        assert_eq!(copy["image"], 5);
        assert_eq!(copy["attempt"], 2);
        assert_eq!(copy[RETRY_AT], 1760.);
        assert!(deferred(&rows[1], &p2, 1760., "model").is_none());
        rows[0] = json!({"status":"GRADED"});
        assert_eq!(
            fit(&mut rows, &photos, Some(2020.), 1705.),
            (Some(55), false)
        );
        rows = [failed(1, 2), failed(2, 1)];
        assert_eq!(
            fit(&mut rows, &photos, Some(2020.), 1640.),
            (Some(60), true)
        );
        assert!(deferred(&rows[0], &p1, 1700., "model").is_some());
        rows[1] = json!({"status":"GRADED"});
        assert_eq!(fit(&mut rows, &photos, Some(2020.), 1700.), (None, true));
        rows[0]["source_key"] = "stale".into();
        assert!(deferred(&rows[0], &p1, 1700., "model").is_none());
    }
}
