//! Worksheet coverage and answer review shared by the worker and workbench.
mod photos;
mod planning;
#[cfg(feature = "native-ocr")]
pub(crate) use planning::same_label;
pub(crate) mod summary;
mod supplements;

use fancy_regex::Regex;
pub use photos::{Printed, bind_photo_requests, printed};
pub(crate) use photos::quoted_source_pages;
pub use planning::{
    bind_marked_tasks, followup_batch, named_only_numbers, numbered_photo_tasks,
    respect_numbered_questions, restrict_named_tasks, unpictured_method_question,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock, Mutex},
};
pub use summary::{check_concluded, check_summary};
pub(crate) fn paper_marks(digest:&str)->&'static [Value]{parts(&SPEC["paper_marks"][digest])}
pub use supplements::{disclose_pending_reference, queue_missing_photos, source_disclosure_parts};

static SPEC: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../resources/question_review.json"))
        .expect("review constants")
});
pub(crate) fn rx(pattern: &str) -> Arc<Regex> {
    static CACHE: LazyLock<Mutex<HashMap<String, Arc<Regex>>>> = LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(regex) = cache.get(pattern) {
        return regex.clone();
    }
    let regex = Arc::new(
        Regex::new(pattern)
            .unwrap_or_else(|e| panic!("Invalid worksheet expression {pattern}: {e}")),
    );
    if cache.len() >= 2048 {
        cache.clear()
    }
    cache.insert(pattern.into(), regex.clone());
    regex
}
fn re(key: &str) -> Arc<Regex> {
    rx(SPEC[key].as_str().unwrap())
}
fn parts(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
fn ns(v: &Value) -> BTreeSet<i64> {
    parts(v).iter().filter_map(Value::as_i64).collect()
}
fn numbers(text: &str) -> BTreeSet<i64> {
    crate::intake_text::question_numbers(text)
        .expect("question numbers")
        .into_iter()
        .map(i64::from)
        .collect()
}
fn matched(pattern: &str, text: &str) -> bool {
    rx(pattern).is_match(text).unwrap_or(false)
}
