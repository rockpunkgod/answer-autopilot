use super::*;
use answer_autopilot::{
    config::Settings,
    cursor::{delivery, fingerprint, reader_data, reader_roles},
    store::{Store, rows},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const GROUP: &str = "合成群";
const AT: &str = "2026-01-01T00:33:26+09:00";
const LABEL: &str = "Inside the workshop, every visitor drew a different pattern";
const PAGE: &str = "Beyond the quiet village a clockmaker kept a notebook filled with drawings. Each evening the visitors gathered around a wooden table to compare their sketches and describe the smallest wheels.";

// Independent OCR reads of a thumbnail and an original frequently disagree on single letters.
fn thumbnail_text() -> String {
    let mut letters = 0;
    PAGE.chars()
        .map(|c| {
            if c.is_ascii_alphabetic() {
                letters += 1;
                if letters % 17 == 0 {
                    return 'z';
                }
            }
            c
        })
        .collect()
}

// A near-white printed page on near-white chat has no detectable rectangular outline.
// Its isolated grey heading and three closely spaced dark lines form two horizontal ink bands.
// OCR rows are injected at their painted positions. No external font or OCR model is needed.
fn printed_frame() -> Vec<Value> {
    let mut frame = RgbImage::from_pixel(640, 460, Rgb([250; 3]));
    let mut raw = vec![];
    for y in 48..140 {
        for x in 34..375 {
            frame.put_pixel(x, y, Rgb([251; 3]));
        }
    }
    let mut line = |x: u32, y: u32, width: u32, tone: u8, text: &str| {
        for dy in 0..10 {
            for dx in 0..width {
                if dx % 5 < 2 || dy == 5 && dx % 5 < 4 {
                    frame.put_pixel(x + dx, y + dy, Rgb([tone; 3]));
                }
            }
        }
        raw.push((
            [x as i32, y as i32, (x + width - 1) as i32, (y + 9) as i32],
            text.to_owned(),
            0.99,
        ));
    };
    line(300, 24, 40, 125, "0:33");
    line(40, 52, 320, 147, LABEL);
    let noisy = thumbnail_text();
    let words: Vec<_> = noisy.split_whitespace().collect();
    for (i, part) in words.chunks(11).enumerate() {
        line(40, 80 + 12 * i as u32, 320, 40, &part.join(" "));
    }
    line(300, 157, 40, 125, "0:33");
    line(40, 185, 20, 145, "S2");
    line(40, 422, 92, 40, "26题讲解");
    for (top, seed) in [(213, 7), (313, 17)] {
        for y in top..top + 80 {
            for x in 38..285 {
                let v = (30 + (x * seed + y * 5) % 155) as u8;
                frame.put_pixel(x, y, Rgb([v; 3]));
            }
        }
    }
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 460,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background: [250; 3],
    };
    parse_rows(&frame, &layout, &raw, &mut |_| None, None, 0)
        .unwrap()
        .messages
        .iter()
        .map(|m| m.record())
        .collect()
}

#[derive(Default)]
struct Material {
    originals: BTreeMap<usize, &'static str>,
    reads: Vec<usize>,
    captures: Vec<(usize, i64)>,
}

impl reader_data::Material for Material {
    fn photo(
        &mut self,
        _: &Connection,
        index: usize,
    ) -> delivery::Result<(String, Option<String>)> {
        self.reads.push(index);
        Ok((
            self.originals
                .get(&index)
                .ok_or_else(|| delivery::Error::Input(format!("合成图片 {index} 读取失败")))?
                .to_string(),
            Some(format!("synthetic-{index}.png")),
        ))
    }
    fn save_thumb(&mut self, _: usize, _: i64) {}
    fn teacher_ack(&mut self, _: &str) -> Option<bool> {
        unreachable!()
    }
    fn unattributed(&mut self, index: usize, mid: i64) {
        self.captures.push((index, mid));
    }
}

fn ingest(db: &mut Connection, view: &[Value], material: &mut Material, first: bool) {
    try_ingest(db, view, material, first, &[]).unwrap();
}

fn try_ingest(
    db: &mut Connection,
    view: &[Value],
    material: &mut Material,
    first: bool,
    staff: &[&str],
) -> delivery::Result<bool> {
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(home.path());
    settings.values["local_intent_enabled"] = false.into();
    settings.values["staff_names"] = json!(staff);
    reader_data::ingest(
        db,
        &mut Default::default(),
        &settings,
        GROUP,
        view,
        first,
        AT,
        100.,
        material,
        &mut Default::default(),
    )
}

fn photo(side: &str, name: &str) -> Value {
    json!({"side":side,"kind":"image","sender":name,"fingerprint":"01".repeat(128)})
}

fn text(sender: &str, body: &str) -> Value {
    json!({"side":"left","kind":"text","sender":sender,"text":body,
        "fingerprint":fingerprint::text_key(body)})
}

#[test]
fn fs_read_054_faint_page_edge_separates_the_heading_from_the_printed_body() {
    let view = printed_frame();
    assert_eq!(view.len(), 6, "{view:?}");
    assert_eq!(view[0]["side"], "center");
    assert_eq!(view[2]["side"], "center");
    assert_eq!(view[0]["text"], "0:33");
    assert_eq!(view[2]["text"], view[0]["text"]);
    assert_eq!(view[1]["side"], "left");
    assert_eq!(view[1]["kind"], "text");
    assert_eq!(view[1]["sender"], LABEL);
    assert_eq!(
        fingerprint::text_key(view[1]["text"].as_str().unwrap()),
        fingerprint::text_key(&thumbnail_text())
    );
}

#[test]
fn fs_read_054_printed_page_creates_only_the_real_ticket() {
    let view = printed_frame();
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    let db = store.connection_mut();
    let mut material = Material {
        originals: [(3, PAGE), (4, "The second synthetic page.")].into(),
        ..Default::default()
    };
    ingest(db, &view, &mut material, true);
    let tickets = rows(db, "SELECT id,student FROM questions", []).unwrap();
    assert_eq!(tickets.len(), 1);
    assert_eq!(tickets[0]["student"], "S2");
    let saved = rows(db, "SELECT * FROM messages ORDER BY id", []).unwrap();
    assert_eq!(saved.len(), 6);
    for (row, kind) in saved[3..].iter().zip(["image", "image", "text"]) {
        assert_eq!(row["question_id"], tickets[0]["id"]);
        assert_eq!(row["kind"], kind);
    }
    assert_eq!(saved[3]["text"], PAGE);
    assert_eq!(saved[5]["text"], "26题讲解");
    assert_eq!(saved[1]["role"], "unattributed");
    assert_eq!(saved[1]["sender"], "");
    assert!(saved[1]["question_id"].is_null());
    assert_eq!(saved[1]["fingerprint"], view[1]["fingerprint"]);
    assert_eq!(material.captures, [(1, saved[1]["id"].as_i64().unwrap())]);
    let warnings = rows(db, "SELECT text FROM events WHERE level='WARN'", []).unwrap();
    assert!(
        warnings
            .iter()
            .any(|e| e["text"].as_str().unwrap().contains("昵称行疑似正文"))
    );

    // A restart aligning against the stored history still skips the whole read.
    ingest(db, &view, &mut material, true);
    assert_eq!(rows(db, "SELECT id FROM messages", []).unwrap().len(), 6);
    assert_eq!(material.reads, [3, 4]);
    assert_eq!(store.get("senders:合成群").unwrap(), Some(json!(["S2"])));
    assert_eq!(
        store.get("rejected_senders:合成群").unwrap(),
        Some(json!([LABEL]))
    );
    assert_eq!(
        store.get("cursor_shadow_reports:合成群").unwrap(),
        Some(json!([100.0]))
    );
}

#[test]
fn fs_read_054_sentence_label_without_a_photo_needs_length_and_sentence_punctuation() {
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    let long = "甲".repeat(64) + "，乙";
    let view = [
        text("At noon, six small clocks chimed", "甲"),
        text(&long, "乙"),
        text("Junior English Club (Monday Morning Group)", "丙"),
        text("Mira, Jay and Lee", "丁"),
        text("A.B.C.D.E.F", "戊"),
    ];
    let mut material = Material::default();
    let db = store.connection_mut();
    ingest(db, &view, &mut material, false);
    let saved = rows(db, "SELECT role, question_id FROM messages ORDER BY id", []).unwrap();
    assert_eq!(saved.len(), view.len());
    for (i, row) in saved.iter().enumerate() {
        assert_eq!(row["question_id"].is_null(), i < 2);
        assert_eq!(row["role"], if i < 2 { "unattributed" } else { "student" });
    }
    assert_eq!(
        material
            .captures
            .iter()
            .map(|&(i, _)| i)
            .collect::<Vec<_>>(),
        [0, 1]
    );
}

#[test]
fn fs_read_054_noisy_echo_in_either_direction_requires_a_nearby_image() {
    let noisy = thumbnail_text();
    assert!(
        fingerprint::shared_run(&fingerprint::text_key(&noisy), &fingerprint::text_key(PAGE)) <= 21
    );
    for (photo, candidate, rejected) in [(0, 2, true), (2, 0, true), (3, 0, false)] {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.put("senders:隔壁群", &json!(["Newcomer"])).unwrap();
        let db = store.connection_mut();
        let mut view =
            vec![json!({"side":"center","kind":"text","text":"0:33","fingerprint":"033"}); 4];
        view[candidate] = text("Newcomer", &noisy);
        view[photo] = json!({"side":"left","kind":"image","sender":"S2","fingerprint":"abcdef"});
        let mut material = Material {
            originals: [(photo, PAGE)].into(),
            ..Default::default()
        };
        ingest(db, &view, &mut material, false);
        let row =
            &rows(db, "SELECT role,question_id FROM messages ORDER BY id", []).unwrap()[candidate];
        assert_eq!(row["question_id"].is_null(), rejected);
        assert_eq!(material.reads, [photo]);
        assert_eq!(material.captures.len(), usize::from(rejected));
        let warnings = rows(
            db,
            "SELECT text FROM events WHERE text LIKE '%相邻图片%'",
            [],
        )
        .unwrap();
        assert_eq!(warnings.len(), usize::from(rejected));
        let known = store.get("senders:合成群").unwrap().unwrap();
        assert_eq!(
            known.as_array().unwrap().contains(&json!("Newcomer")),
            !rejected
        );
    }
}

#[test]
fn fs_read_054_real_names_known_pastes_and_unrelated_long_text_are_received() {
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    store.put("senders:合成群", &json!([LABEL])).unwrap();
    let db = store.connection_mut();
    let mut view: Vec<_> = [
        "ILC-LJ",
        "80s",
        "Nuyoah",
        "班主任-晓晓老师(班主任-晓晓老师)",
    ]
    .map(|name| text(name, "请讲解这道合成题"))
    .into();
    view.push(text(LABEL, PAGE));
    view.push(json!({"side":"left","kind":"image","sender":"S2","fingerprint":"abcdef"}));
    view.push(text(
        "Robin",
        "Please explain how a compass works when a traveler walks along the northern coast.",
    ));
    view.push(text("Jade", &format!("{PAGE} 这段怎么翻译？")));
    let mut material = Material {
        originals: [(5, PAGE)].into(),
        ..Default::default()
    };
    ingest(db, &view, &mut material, false);
    let tickets = rows(db, "SELECT student FROM questions ORDER BY id", []).unwrap();
    assert_eq!(
        tickets.iter().map(|q| &q["student"]).collect::<Vec<_>>(),
        view.iter().map(|m| &m["sender"]).collect::<Vec<_>>()
    );
    assert!(material.captures.is_empty());
    assert_eq!(material.reads, [5]);
}

#[test]
fn fs_read_054_new_student_can_quote_their_own_photo_in_english() {
    let question = "How could the clockmaker know which wheel belonged inside the wooden case?";
    let view = [photo("left", "Robin"), text("Robin", question)];
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    let mut material = Material {
        originals: [(0, question)].into(),
        ..Default::default()
    };
    let db = store.connection_mut();
    ingest(db, &view, &mut material, false);
    let tickets = rows(db, "SELECT id, student FROM questions", []).unwrap();
    assert_eq!(tickets.len(), 1);
    assert_eq!(tickets[0]["student"], "Robin");
    let saved = rows(
        db,
        "SELECT kind, question_id, text FROM messages ORDER BY id",
        [],
    )
    .unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0]["kind"], "image");
    assert_eq!(saved[1]["kind"], "text");
    assert_eq!(saved[1]["text"], question);
    assert!(saved.iter().all(|r| r["question_id"] == tickets[0]["id"]));
    assert!(material.captures.is_empty());
}

#[test]
fn fs_read_054_reset_cannot_teach_a_rejected_echo_label() {
    let view = [text("Passage B", PAGE), photo("left", "S2")];
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    let mut material = Material {
        originals: [(1, PAGE)].into(),
        ..Default::default()
    };
    ingest(store.connection_mut(), &view, &mut material, false);
    assert_eq!(
        store.get("rejected_senders:合成群").unwrap(),
        Some(json!(["Passage B"]))
    );
    reader_data::reset(store.connection_mut(), GROUP, &view[..1], &json!({}), AT).unwrap();
    assert_eq!(store.get("senders:合成群").unwrap(), Some(json!(["S2"])));

    reader_roles::canonical(store.connection(), "隔壁群", "Passage B", false).unwrap();
    assert_eq!(
        store.get("senders:隔壁群").unwrap(),
        Some(json!(["Passage B"]))
    );
    store
        .put("senders:合成群", &json!(["S2", "Passage B"]))
        .unwrap();
    ingest(store.connection_mut(), &view, &mut material, false);
    assert_eq!(material.captures.len(), 1);
    assert_eq!(
        rows(
            store.connection(),
            "SELECT student FROM questions WHERE student='Passage B'",
            []
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn fs_read_054_sentence_label_is_not_learned_even_before_inspection() {
    let store = Store::open(":memory:".as_ref()).unwrap();
    reader_roles::canonical(store.connection(), GROUP, LABEL, false).unwrap();
    assert_eq!(store.get("senders:合成群").unwrap(), None);
}

#[test]
fn fs_read_054_half_overlap_and_short_verbatim_quote_are_received() {
    let half = "Beyond the quiet village a clockmaker kept a notebook filled with drawings. My younger sister prefers exploring the mountains with her friends during summer.";
    let short = "compare their sketches and";
    assert!((20..30).contains(&fingerprint::text_key(short).len()));
    assert!(PAGE.contains(short));
    for body in [half, short] {
        let view = [text("Robin", body), photo("left", "S2")];
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        let mut material = Material {
            originals: [(1, PAGE)].into(),
            ..Default::default()
        };
        let db = store.connection_mut();
        ingest(db, &view, &mut material, false);
        let saved = rows(
            db,
            "SELECT text FROM messages WHERE sender='Robin' AND question_id IS NOT NULL",
            [],
        )
        .unwrap();
        assert_eq!(saved, [json!({"text": body})], "{body}");
        assert!(material.captures.is_empty());
    }
}

#[test]
fn fs_read_054_right_staff_and_pre_boundary_images_are_never_opened_for_echoes() {
    for (side, author, historical) in [
        ("right", "本人", false),
        ("left", "任课老师", false),
        ("left", "答疑助教", false),
        ("left", "S2", true),
    ] {
        let mut view = vec![photo(side, author), text("Newcomer", PAGE)];
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        let db = store.connection_mut();
        if historical {
            view.insert(0, text("S2", "昨天的合成题目"));
            reader_data::reset(db, GROUP, &view[..2], &json!({}), AT).unwrap();
        }
        let mut material = Material::default();
        try_ingest(db, &view, &mut material, historical, &["老师", "助教"]).unwrap();
        assert!(material.reads.is_empty(), "{side} {author}");
        assert!(material.captures.is_empty());
        assert_eq!(
            rows(db, "SELECT student FROM questions", []).unwrap(),
            [json!({"student":"Newcomer"})]
        );
        assert_eq!(
            rows(db, "SELECT id FROM messages", []).unwrap().len(),
            view.len()
        );
    }
}

#[test]
fn fs_read_054_failed_original_is_read_once_and_reported_by_ingest() {
    let view = [
        text("Robin", PAGE),
        photo("left", "S2"),
        text("Morgan", PAGE),
    ];
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    let mut material = Material::default();
    let error = try_ingest(store.connection_mut(), &view, &mut material, false, &[]).unwrap_err();
    assert!(matches!(error, delivery::Error::Input(s) if s == "合成图片 1 读取失败"));
    assert_eq!(material.reads, [1]);
    assert_eq!(
        rows(store.connection(), "SELECT student FROM questions", []).unwrap(),
        [json!({"student":"Robin"})]
    );
}
