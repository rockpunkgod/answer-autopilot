use answer_autopilot::usage::{Usage, prompt_blocks};
use serde_json::{Map, Value, json};
use std::thread;

#[test]
fn workers_keep_their_initiating_ticket() {
    let temp = tempfile::tempdir().unwrap();
    let root = Usage::new(temp.path());
    let at = 1_795_950_000.0;
    thread::scope(|s| {
        for id in [71, 72] {
            let ticket = root.for_question(id);
            let unassigned = root.clone();
            s.spawn(move || {
                thread::scope(|nested| {
                    nested.spawn(|| ticket.record_at(at, "u2", "grade", "", &Map::new(), None));
                    ticket.record_at(at, "youdao", "erase", "", &Map::new(), None);
                });
                unassigned.record_at(at, "deepseek", "ping", "", &Map::new(), None);
            });
        }
    });
    let receipts = root.lines_at(at, at);
    assert_eq!(receipts.len(), 6);
    for id in [71, 72] {
        let mut providers: Vec<_> = receipts
            .iter()
            .filter(|r| r["question_id"] == id)
            .map(|r| r["provider"].as_str().unwrap())
            .collect();
        providers.sort();
        assert_eq!(providers, ["u2", "youdao"]);
    }
    assert!(
        receipts
            .iter()
            .filter(|r| r["purpose"] == "ping")
            .all(|r| r["question_id"] == Value::Null)
    );
}

#[test]
fn usage_append_is_immediate_across_rotation_and_months() {
    let dir = tempfile::tempdir().unwrap();
    let usage = Usage::new(dir.path());
    let at = 1_795_950_000.0;
    let next = at + 31.0 * 86400.0;
    let write = |id, time| {
        usage.for_question(id).record_at(
            time,
            "fixture",
            "answer",
            "",
            &Map::from_iter([("prompt".to_string(), json!(id))]),
            Some(json!(["large".repeat(2048)])),
        );
    };
    write(1, at);
    let path = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(usage.lines_at(at, at).len(), 1);
    std::fs::rename(&path, path.with_extension("old")).unwrap();
    write(2, at);
    write(3, at + 1.0);
    write(4, next);
    write(5, at + 2.0);
    assert_eq!(usage.lines_at(at, next).len(), 4);
    let summary = usage.summary_at(31.0 * 24.0, next);
    assert_eq!(summary["fixture"]["answer"], json!({"calls":4,"prompt":14}));
}

#[test]
fn opaque_content_and_unsupported_parts() {
    let text = "题".repeat(683);
    let data = format!("data:image/jpeg;base64,{}", "A".repeat(9000));
    let messages = [json!({"role":"user","content":[{"type":"text","text":text},
        {"type":"image_url","image_url":{"url":data}}]})];
    let blocks = prompt_blocks(&messages).unwrap();
    assert_eq!(blocks[0][3], 2049);
    assert_eq!(
        blocks[0][4]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["512", "2048", "2049"]
    );
    assert_eq!(blocks[1][4].as_object().unwrap().len(), 1);
    assert!(prompt_blocks(&[json!({"content":[{"type":"audio"}]})]).is_none());
    assert!(prompt_blocks(&[json!({"content":false})]).is_none());
}
