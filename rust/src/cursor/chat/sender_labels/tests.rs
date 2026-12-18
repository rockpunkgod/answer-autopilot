use super::*;
use crate::cursor::{
    chat::{Layout, Row, frame_rows},
    controls::Rect,
    read_anchor, receipts, state,
};

const BG: [u8; 3] = [245, 247, 250];

// Synthetic strokes, rendered by area sampling at fractional device coordinates.
fn stroke(c: char, x: i32, y: i32) -> bool {
    let within = |v, l, r| (l..=r).contains(&v);
    let frame = within(x, 1, 14) && within(y, 2, 15) && (x <= 2 || x >= 13 || y <= 3 || y >= 14);
    match c {
        '日' => frame || within(x, 2, 13) && within(y, 8, 9),
        '目' => frame || within(x, 2, 13) && (within(y, 6, 7) || within(y, 10, 11)),
        '田' | '由' | '甲' | '申' => {
            frame
                || within(x, 2, 13) && within(y, 8, 9)
                || within(x, 7, 8)
                    && within(
                        y,
                        if matches!(c, '由' | '申') { 0 } else { 2 },
                        if matches!(c, '甲' | '申') { 18 } else { 15 },
                    )
        }
        '未' | '末' => {
            within(x, 7, 8) && within(y, 0, 17)
                || within(y, 3, 4)
                    && within(
                        x,
                        if c == '未' { 3 } else { 0 },
                        if c == '未' { 12 } else { 15 },
                    )
                || within(y, 7, 8)
                    && within(
                        x,
                        if c == '末' { 3 } else { 0 },
                        if c == '末' { 12 } else { 15 },
                    )
                || within(y, 8, 15) && (x == 15 - y || x == y)
        }
        _ => panic!("missing synthetic glyph"),
    }
}

fn frame(labels: &[(&str, &str, f64)], dx: f32, scale: f32) -> Vec<ChatMessage> {
    let mut image = RgbImage::from_pixel(360, (labels.len() * 115 + 12) as u32, Rgb(BG));
    let layout = Layout {
        background: BG,
        chat: Rect {
            left: 0,
            top: 0,
            right: 360,
            bottom: image.height() as i32,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
    };
    let mut rows: Vec<Row> = vec![];
    for (i, &(glyphs, ocr, confidence)) in labels.iter().enumerate() {
        let y = 9 + i as u32 * 115;
        let width = (glyphs.chars().count() as f32 * 19. * scale).ceil() as u32 + 2;
        for yy in 0..22 {
            for xx in 0..width {
                let mut hits = 0;
                for sy in 0..8 {
                    for sx in 0..8 {
                        let x = ((xx as f32 + (sx as f32 + 0.5) / 8. - dx) / scale).floor() as i32;
                        let y = ((yy as f32 + (sy as f32 + 0.5) / 8.) / scale).floor() as i32;
                        if x >= 0
                            && glyphs
                                .chars()
                                .nth((x / 19) as usize)
                                .is_some_and(|c| stroke(c, x % 19, y))
                        {
                            hits += 1;
                        }
                    }
                }
                image.put_pixel(
                    24 + xx,
                    y + yy,
                    Rgb(BG.map(|v| v - (hits * 110 / 64) as u8)),
                );
            }
        }
        let badge = 24 + width + 2;
        for yy in y + 2..y + 16 {
            for x in badge..badge + 42 {
                if (x - badge) % 7 < 3 || (yy - y) % 7 == 3 {
                    image.put_pixel(x, yy, Rgb([46, 173, 96]));
                }
            }
        }
        rows.push((
            [24, y as i32, (badge - 2) as i32, (y + 18) as i32],
            ocr.into(),
            confidence,
        ));
        rows.push((
            [
                badge as i32,
                (y + 1) as i32,
                (badge + 42) as i32,
                (y + 16) as i32,
            ],
            "@微信".into(),
            0.99,
        ));
        let photo = i == 0 && labels.len() > 1;
        for yy in y + 28..y + if photo { 98 } else { 62 } {
            for x in 28..182 {
                let grey = if photo {
                    40 + ((x * 3 + yy * 5) % 118) as u8
                } else {
                    221
                };
                image.put_pixel(x, yy, Rgb([grey; 3]));
            }
        }
        if !photo {
            rows.push((
                [32, (y + 31) as i32, 180, (y + 56) as i32],
                format!("请说明合成练习第{i}项的判断理由并给出具体依据"),
                0.99,
            ));
        }
    }
    frame_rows(&image, &layout, &rows, &mut |_| None, None, 0)
        .unwrap()
        .messages
}

#[test]
fn fs_read_051_label_identity_and_old_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    let store = crate::store::Store::open(&path).unwrap();
    let db = store.connection();
    db.execute(
        "INSERT INTO kv(key,value) VALUES('senders:练习组','[\"乙\"]')",
        [],
    )
    .unwrap();
    let mut rows = frame(
        &[("甲", "乙", 0.78), ("甲", "甲", 0.97), ("日", "丙", 0.95)],
        0.,
        1.,
    );
    assert_eq!(
        rows.iter().map(|m| m.kind).collect::<Vec<_>>(),
        ["image", "text", "text"]
    );
    let old: Vec<_> = rows[..2].iter().rev().map(ChatMessage::record).collect();
    finish(&mut rows, 5, Some((&path, "练习组"))).unwrap();
    assert_eq!(state::PARSER_VERSION, 10);
    assert_eq!(
        rows.iter().map(|m| m.sender.as_str()).collect::<Vec<_>>(),
        ["乙", "乙", "丙"]
    );
    assert_eq!(rows[1].extra["sender_label_merged"], 1);
    assert!(rows[0].extra.get("sender_label_merged").is_none());
    let visible: Vec<_> = rows.iter().map(ChatMessage::record).collect();
    assert!(!visible[1]["extra"].to_string().contains('甲'));
    let mut without_legacy = visible[1].clone();
    without_legacy["extra"] = json!({});
    assert_eq!(
        read_anchor::anchor(
            &[without_legacy],
            &old[..1],
            "2026-01-01T12:00:00+09:00",
            "",
            true,
            false,
            &mut Default::default()
        ),
        None
    );
    assert_eq!(
        read_anchor::anchor(
            &visible,
            &old,
            "2026-01-01T12:00:00+09:00",
            "",
            false,
            false,
            &mut Default::default()
        ),
        Some(1)
    );

    let mut later = frame(&[("甲", "丁", 0.99)], 0.18, 1.012);
    finish(&mut later, 0, Some((&path, "练习组"))).unwrap();
    assert_eq!(later[0].sender, "乙");
    let mut larger = frame(&[("甲", "丁", 0.91)], 0.32, 1.04);
    finish(&mut larger, 0, Some((&path, "练习组"))).unwrap();
    assert_eq!(larger[0].sender, "乙");
    let mut other = frame(&[("甲", "丁", 0.99)], 0.18, 1.012);
    finish(&mut other, 0, Some((&path, "隔壁组"))).unwrap();
    assert_eq!(other[0].sender, "丁");
    assert_eq!(
        ledger::kv(db, "sender_labels:练习组")
            .unwrap()
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let page = |rows| receipts::ChatPage {
        rows,
        chat: Rect::default(),
    };
    let before = receipts::capture_boundary(db, "练习组", &page(visible[..2].to_vec())).unwrap();
    let mut next = frame(&[("甲", "丁", 0.95), ("甲", "丁", 0.94)], 0.18, 1.012);
    finish(&mut next, 0, Some((&path, "练习组"))).unwrap();
    let mut after: Vec<_> = next.iter().map(ChatMessage::record).collect();
    after[0]["fingerprint"] = json!(
        rows[0]
            .fingerprint
            .chars()
            .map(|c| if c == '1' { '0' } else { '1' })
            .collect::<String>()
    );
    assert!(!receipts::same(&after[0], &visible[0]));
    after
        .push(json!({"side":"right","kind":"text","sender":"","text":"收到","fingerprint":"收到"}));
    struct OnePage(Option<receipts::ChatPage>);
    impl receipts::Pages for OnePage {
        fn page(&mut self, _: usize) -> Result<Option<receipts::ChatPage>> {
            Ok(self.0.take())
        }
        fn content_shift(&mut self, _: usize, _: usize) -> Result<Option<i32>> {
            Ok(None)
        }
    }
    assert_eq!(
        receipts::recover(&mut OnePage(Some(page(after))), "收到", &before).unwrap(),
        Some(true)
    );
}

#[test]
fn fs_read_051_known_name_corrects_saved_guess() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    let store = crate::store::Store::open(&path).unwrap();
    let db = store.connection();
    db.execute(
        "INSERT INTO kv(key,value) VALUES('senders:练习组','[\"乙\",\"丙\"]')",
        [],
    )
    .unwrap();
    let saved = || ledger::kv(db, "sender_labels:练习组").unwrap().unwrap();
    let mut initial = frame(&[("甲", "丁", 0.99)], 0., 1.);
    finish(&mut initial, 0, Some((&path, "练习组"))).unwrap();
    assert_eq!(initial[0].sender, "丁");
    let original = saved();
    assert_eq!(original[0][1], "丁");

    let mut corrected = frame(&[("甲", "乙", 0.8), ("甲", "丁", 0.99)], 0., 1.);
    finish(&mut corrected, 0, Some((&path, "练习组"))).unwrap();
    assert!(corrected.iter().all(|r| r.sender == "乙"));
    let canonical = saved();
    assert_eq!(canonical, json!([[original[0][0], "乙"]]));

    let mut later = frame(&[("甲", "丁", 0.99)], 0.18, 1.012);
    finish(&mut later, 0, Some((&path, "练习组"))).unwrap();
    assert_eq!(later[0].sender, "乙");
    assert_eq!(saved(), canonical);

    for labels in [
        vec![("甲", "丙", 0.99), ("甲", "丁", 0.9)],
        vec![("甲", "乙", 0.8), ("甲", "丙", 0.99)],
        vec![("日", "乙", 0.8), ("日", "丙", 0.99)],
        vec![("日", "乙", 0.8), ("日", "丙", 0.99), ("日", "丁", 0.9)],
    ] {
        let mut ambiguous = frame(&labels, 0., 1.);
        finish(&mut ambiguous, 0, Some((&path, "练习组"))).unwrap();
        assert_eq!(
            ambiguous
                .iter()
                .map(|r| r.sender.as_str())
                .collect::<Vec<_>>(),
            labels.iter().map(|r| r.1).collect::<Vec<_>>()
        );
        assert!(
            ambiguous
                .iter()
                .all(|r| r.extra.get("sender_label_merged").is_none())
        );
        assert_eq!(saved(), canonical);
    }
}

#[test]
fn fs_read_052_blank_sender_neither_supplies_nor_adopts_a_label() {
    let blank = crate::cursor::fingerprint::blank_sender(b"synthetic avatar");
    for (named_score, blank_score) in [(0.99, 0.8), (0.8, 0.99)] {
        let mut rows = frame(
            &[("甲", "甲", named_score), ("甲", "乙", blank_score)],
            0.,
            1.,
        );
        rows[1].sender = blank.clone();
        finish(&mut rows, 0, None).unwrap();
        assert_eq!(rows[0].sender, "甲");
        assert_eq!(rows[1].sender, blank);
        assert!(
            rows.iter()
                .all(|m| m.extra.get("sender_label_merged").is_none())
        );
    }
}

#[test]
fn fs_read_051_similar_glyphs_and_ties() {
    for (a, b) in [
        ("日", "目"),
        ("甲", "由"),
        ("田", "申"),
        ("甲", "申"),
        ("由", "申"),
        ("未", "末"),
        ("日甲", "日由"),
        ("甲甲未", "甲甲末"),
    ] {
        let mut rows = frame(&[(a, "一", 0.95), (b, "二", 0.8)], 0., 1.);
        finish(&mut rows, 0, None).unwrap();
        assert_eq!(
            (&*rows[0].sender, &*rows[1].sender),
            ("一", "二"),
            "{a}/{b}"
        );
    }
    for (scores, expected) in [([0.8, 0.9, 0.8], "二"), ([0.9, 0.9, 0.9], "一")] {
        let mut rows = frame(
            &[
                ("甲", "二", scores[0]),
                ("甲", "二", scores[1]),
                ("甲", "一", scores[2]),
                ("甲", "一", scores[2]),
                ("甲", "一", scores[2]),
            ],
            0.,
            1.,
        );
        finish(&mut rows, 0, None).unwrap();
        assert!(rows.iter().all(|r| r.sender == expected));
    }
    let mut rows = frame(
        &[("甲", "一", 0.9), ("甲", "二", 0.9), ("甲", "三", 0.99)],
        0.,
        1.,
    );
    let visual = crate::cursor::fingerprint::visual_sender(b"synthetic icon");
    rows[2].sender = visual.clone();
    finish(&mut rows, 0, None).unwrap();
    assert_eq!(rows[0].sender, "一");
    assert_eq!(rows[1].sender, "一");
    // The unread line shows the same nickname, so it takes the read name (AA-170).
    assert_eq!(rows[2].sender, "一");
    assert_eq!(rows[2].extra["sender_label_merged"], visual.chars().count());
}

#[test]
fn fs_read_155_unread_nickname_lines_keep_one_identity() {
    use crate::cursor::fingerprint::{is_visual_sender, visual_sender};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    let store = crate::store::Store::open(&path).unwrap();
    let db = store.connection();
    let group = Some((path.as_path(), "练习组"));
    let stored = |key: &str| ledger::kv(db, &format!("{key}:练习组")).unwrap();
    // OCR missed both nickname lines and each crop gave its own pixel identity:
    // one student's photo and question became two senders.
    let unread = |rows: &mut Vec<ChatMessage>, seeds: &[&str]| {
        for (m, seed) in rows.iter_mut().zip(seeds) {
            m.sender = visual_sender(seed.as_bytes());
        }
    };
    let mut rows = frame(&[("甲", "☁", 0.9), ("甲", "☁", 0.9)], 0., 1.);
    assert_eq!(
        rows.iter().map(|m| m.kind).collect::<Vec<_>>(),
        ["image", "text"]
    );
    assert!(
        rows.iter()
            .all(|m| is_visual_sender(&m.sender) && m.extra.get("_label").is_some())
    );
    // The second crop came out a pixel different.
    rows[1].sender = visual_sender(b"second crop");
    let first = rows[0].sender.clone();
    let old: Vec<_> = rows.iter().rev().map(ChatMessage::record).collect();
    finish(&mut rows, 7, group).unwrap();
    assert!(rows.iter().all(|m| m.sender == first));
    assert!(rows[0].extra.get("sender_label_merged").is_none());
    assert_eq!(rows[1].extra["sender_label_merged"], first.chars().count());
    assert_eq!(
        stored("sender_visuals").unwrap().as_array().unwrap().len(),
        1
    );
    assert!(stored("sender_labels").is_none());
    // A read position saved by parser v7 still anchors on the renamed bubble.
    let visible: Vec<_> = rows.iter().map(ChatMessage::record).collect();
    let mut without_legacy = visible[1].clone();
    without_legacy["extra"] = json!({});
    assert_eq!(
        read_anchor::anchor(
            &[without_legacy],
            &old[..1],
            "2026-01-01T12:00:00+09:00",
            "",
            true,
            false,
            &mut Default::default()
        ),
        None
    );
    assert_eq!(
        read_anchor::anchor(
            &visible,
            &old,
            "2026-01-01T12:00:00+09:00",
            "",
            false,
            false,
            &mut Default::default()
        ),
        Some(1)
    );

    // A later screen, shifted and scaled, keeps the stored identity.
    let mut later = frame(&[("甲", "一", 0.9)], 0.18, 1.012);
    unread(&mut later, &["third crop"]);
    finish(&mut later, 0, group).unwrap();
    assert_eq!(later[0].sender, first);
    // A different nickname is someone else.
    let mut other = frame(&[("日", "一", 0.9)], 0., 1.);
    unread(&mut other, &["other crop"]);
    finish(&mut other, 0, group).unwrap();
    assert_eq!(other[0].sender, visual_sender(b"other crop"));
    assert_eq!(
        stored("sender_visuals").unwrap().as_array().unwrap().len(),
        2
    );

    // Once a line with these pixels is read, unread lines take that name; the
    // unread identity never names a read line and never enters its store.
    let mut mixed = frame(&[("甲", "乙", 0.95), ("甲", "一", 0.9)], 0., 1.);
    mixed[1].sender = visual_sender(b"fourth crop");
    finish(&mut mixed, 0, group).unwrap();
    assert!(mixed.iter().all(|m| m.sender == "乙"));
    let labels = stored("sender_labels").unwrap();
    assert!(!labels.to_string().contains("wx-visual-"));
    let mut again = frame(&[("甲", "一", 0.9)], 0.32, 1.04);
    unread(&mut again, &["fifth crop"]);
    finish(&mut again, 0, group).unwrap();
    assert_eq!(again[0].sender, "乙");
    // Two read names on the same pixels: leave the unread line alone.
    db.execute(
        "UPDATE kv SET value=json_insert(value,'$[#]',json_array(json_extract(value,'$[0][0]'),'丙')) WHERE key='sender_labels:练习组'",
        [],
    )
    .unwrap();
    let mut split = frame(&[("甲", "一", 0.9)], 0., 1.);
    unread(&mut split, &["sixth crop"]);
    finish(&mut split, 0, group).unwrap();
    assert_eq!(split[0].sender, visual_sender(b"sixth crop"));
    assert!(is_visual_sender(&split[0].sender));
    assert_eq!(
        stored("sender_visuals").unwrap().as_array().unwrap().len(),
        2
    );
}

#[test]
fn fs_read_159_emoji_reading_replaces_the_saved_spelling() {
    use crate::cursor::fingerprint::visual_sender;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    let store = crate::store::Store::open(&path).unwrap();
    let db = store.connection();
    let group = Some((path.as_path(), "练习组"));
    // The roster knows the student by OCR's spelling of an emoji nickname.
    db.execute(
        "INSERT INTO kv(key,value) VALUES('senders:练习组','[\"1.\"]')",
        [],
    )
    .unwrap();
    let saved = || ledger::kv(db, "sender_labels:练习组").unwrap().unwrap();
    let key = |m: &ChatMessage| m.extra["previous_observations"][0]["sender_key"].clone();
    let anchors = |visible: &[Value], old: &[Value], single: bool| {
        read_anchor::anchor(
            visible,
            old,
            "2026-01-01T12:00:00+09:00",
            "",
            single,
            false,
            &mut Default::default(),
        )
    };
    // Parser v8 read both lines as "1." and saved that for these pixels.
    let mut v8 = frame(&[("甲", "1.", 0.9), ("甲", "1.", 0.88)], 0., 1.);
    finish(&mut v8, 0, group).unwrap();
    assert!(v8.iter().all(|m| m.sender == "1."));
    let pixels = saved()[0][0].clone();
    let old: Vec<_> = v8.iter().rev().map(ChatMessage::record).collect();

    // From v9 the emoji is read; one line still comes back as the spelling.
    let mut v9 = frame(&[("甲", "1.", 0.9), ("甲", "1.", 0.88)], 0., 1.);
    v9[0].sender = "🐽.".into();
    finish(&mut v9, 8, group).unwrap();
    assert!(v9.iter().all(|m| m.sender == "🐽."));
    assert_eq!(saved(), json!([[pixels, "🐽.", "1."]]));
    // A read position parser v8 saved still anchors on both lines.
    let visible: Vec<_> = v9.iter().map(ChatMessage::record).collect();
    let mut bare = visible[1].clone();
    bare["extra"] = json!({});
    assert_eq!(anchors(&[bare], &old[..1], true), None);
    assert_eq!(anchors(&visible, &old, false), Some(1));

    // Later screens in the same pass, read or unread, keep that evidence.
    let mut later = frame(&[("甲", "1.", 0.9)], 0.18, 1.012);
    later[0].sender = "🐽.".into();
    finish(&mut later, 8, group).unwrap();
    assert_eq!(later[0].sender, "🐽.");
    assert_eq!(key(&later[0]), json!(visual_sender("1.".as_bytes())));
    let mut unread = frame(&[("甲", "☁", 0.9)], 0.32, 1.04);
    unread[0].sender = visual_sender(b"synthetic crop");
    finish(&mut unread, 8, group).unwrap();
    assert_eq!(unread[0].sender, "🐽.");
    assert_eq!(key(&unread[0]), json!(visual_sender("1.".as_bytes())));
    // Once the read position is saved by v9, the spelling is just renamed.
    let mut current = frame(&[("甲", "1.", 0.9)], 0., 1.);
    finish(&mut current, 0, group).unwrap();
    assert_eq!(current[0].sender, "🐽.");
    assert!(current[0].extra.get("previous_observations").is_none());
    assert_eq!(saved(), json!([[pixels, "🐽.", "1."]]));

    // Without a store, the reading still wins over its spelling in one screen.
    let mut alone = frame(&[("甲", "1.", 0.99), ("甲", "1.", 0.9)], 0., 1.);
    alone[1].sender = "🐽.".into();
    finish(&mut alone, 0, None).unwrap();
    assert!(alone.iter().all(|m| m.sender == "🐽."));

    // Only OCR's spelling of this very emoji gives way: not another emoji reading,
    // not a name the reading does not account for, not two readings at once.
    for (first, second, kept) in [
        ("🐷.", "🐽.", "🐷."),
        ("12", "🐽.", "12"),
        ("1.", "🐽.|🐷.", "1."),
    ] {
        let other = format!("隔壁组{first}");
        let group = Some((path.as_path(), other.as_str()));
        let mut seen = frame(&[("日", "1.", 0.9)], 0., 1.);
        seen[0].sender = first.into();
        finish(&mut seen, 0, group).unwrap();
        let readings: Vec<&str> = second.split('|').collect();
        let labels: Vec<_> = readings.iter().map(|_| ("日", "1.", 0.9)).collect();
        let mut next = frame(&labels, 0., 1.);
        for (m, reading) in next.iter_mut().zip(&readings) {
            m.sender = (*reading).into();
        }
        finish(&mut next, 8, group).unwrap();
        assert!(next.iter().all(|m| m.sender == kept), "{first} {second}");
        let entries = ledger::kv(db, &format!("sender_labels:{other}")).unwrap().unwrap();
        assert_eq!(entries[0][1], kept);
        assert!(entries[0].get(2).is_none());
    }

    // A nickname parser v8 never read is known to its read positions by the
    // unread identity it got then.
    let third = Some((path.as_path(), "第三组"));
    let mut blind = frame(&[("甲", "☁", 0.9)], 0., 1.);
    blind[0].sender = visual_sender(b"first crop");
    finish(&mut blind, 0, third).unwrap();
    let mut read = frame(&[("甲", "1.", 0.9)], 0.18, 1.012);
    read[0].sender = "🐽.".into();
    finish(&mut read, 8, third).unwrap();
    let unread_key = json!(visual_sender(visual_sender(b"first crop").as_bytes()));
    assert_eq!(read[0].sender, "🐽.");
    assert_eq!(key(&read[0]), unread_key);
    // Later screens of the same pass, read or unread, keep that evidence too.
    let mut again = frame(&[("甲", "1.", 0.9)], 0., 1.);
    again[0].sender = "🐽.".into();
    finish(&mut again, 8, third).unwrap();
    assert_eq!(again[0].sender, "🐽.");
    assert_eq!(key(&again[0]), unread_key);
    let mut blind_again = frame(&[("甲", "☁", 0.9)], 0.32, 1.04);
    blind_again[0].sender = visual_sender(b"another crop");
    finish(&mut blind_again, 8, third).unwrap();
    assert_eq!(blind_again[0].sender, "🐽.");
    assert_eq!(key(&blind_again[0]), unread_key);

    // A line on these pixels read as another known sender keeps the old rule:
    // two known names, nothing changes.
    db.execute(
        "INSERT INTO kv(key,value) VALUES('senders:第四组','[\"1.\",\"乙\"]')",
        [],
    )
    .unwrap();
    let fourth = Some((path.as_path(), "第四组"));
    let mut spelled = frame(&[("甲", "1.", 0.9)], 0., 1.);
    finish(&mut spelled, 0, fourth).unwrap();
    let mut both = frame(&[("甲", "1.", 0.9), ("甲", "乙", 0.9)], 0., 1.);
    both[0].sender = "🐽.".into();
    finish(&mut both, 0, fourth).unwrap();
    assert_eq!(
        both.iter().map(|m| m.sender.as_str()).collect::<Vec<_>>(),
        ["🐽.", "乙"]
    );
    let entries = ledger::kv(db, "sender_labels:第四组").unwrap().unwrap();
    assert_eq!(entries[0][1], "1.");
}
