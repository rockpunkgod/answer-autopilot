use super::*;
use answer_autopilot::{
    config::Settings,
    cursor::{delivery, fingerprint, locator, read_anchor, reader_data, reader_roles, state},
    store::Store,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;

const BG: [u8; 3] = [245, 247, 250];
const QUESTION: &str = "请说明合成练习中第三个选项对应哪一句";

fn frame(top: u32, avatar: Option<u8>, label: &str, reread: &str) -> Value {
    fixture(top, avatar, label, reread, false, false, 0)
}

fn fixture(
    top: u32,
    avatar: Option<u8>,
    label: &str,
    reread: &str,
    symbol: bool,
    photo: bool,
    avatar_dy: u32,
) -> Value {
    let mut image = RgbImage::from_pixel(360, 160, Rgb(BG));
    let mut rows = Vec::new();
    if let Some(tone) = avatar {
        for y in 0..30 {
            for x in 0..30 {
                image.put_pixel(
                    4 + x,
                    top + y + avatar_dy,
                    Rgb([tone, 60 + (x * y % 97) as u8, 128]),
                );
            }
        }
    }
    let badge_x = if symbol { 62 } else { 44 };
    if symbol {
        for x in 44..55 {
            for y in 3..13 {
                if !label.is_empty() || (x - 44) % 4 == 0 {
                    image.put_pixel(x, top + y, Rgb([112, 110, 155]));
                }
            }
        }
    }
    if !label.is_empty() {
        for x in badge_x..badge_x + 38 {
            for y in 2..14 {
                if x % 7 < 3 || y == 6 {
                    image.put_pixel(x, top + y, Rgb([53, 164, 84]));
                }
            }
        }
        rows.push((
            [
                badge_x as i32,
                top as i32 + 2,
                badge_x as i32 + 38,
                top as i32 + 14,
            ],
            label.into(),
            0.99,
        ));
    }
    let body_bottom = top + if photo { 96 } else { 64 };
    for y in top + 20..body_bottom {
        for x in 44..292 {
            let grey = if photo { 80 + (x * y % 125) as u8 } else { 220 };
            image.put_pixel(x, y, Rgb([grey; 3]));
        }
    }
    if !photo {
        rows.push((
            [56, top as i32 + 27, 280, top as i32 + 48],
            QUESTION.into(),
            0.99,
        ));
    }
    let layout = Layout {
        chat: Rect {
            left: 40,
            top: 100,
            right: 400,
            bottom: 260,
        },
        header: Default::default(),
        sidebar: Default::default(),
        composer: Default::default(),
        background: BG,
    };
    let retry = || {
        if reread.is_empty() {
            vec![]
        } else {
            vec![([0; 4], reread.into(), 0.99)]
        }
    };
    let parsed = parse_rows(&image, &layout, &rows, &mut |_| Some(retry()), None, 0).unwrap();
    let bubble = parsed
        .messages
        .iter()
        .find(|m| {
            if photo {
                m.kind == "image"
            } else {
                m.text.contains(QUESTION)
            }
        })
        .unwrap();
    bubble.record()
}

#[derive(Default)]
struct Evidence(Vec<(usize, i64)>, Vec<(usize, i64)>);
impl reader_data::Material for Evidence {
    fn photo(&mut self, _: &Connection, _: usize) -> delivery::Result<(String, Option<String>)> {
        unreachable!()
    }
    fn save_thumb(&mut self, _: usize, _: i64) {}
    fn teacher_ack(&mut self, _: &str) -> Option<bool> {
        unreachable!()
    }
    fn unattributed(&mut self, index: usize, mid: i64) {
        self.0.push((index, mid));
    }
    fn unread_nickname(&mut self, index: usize, mid: i64) {
        self.1.push((index, mid));
    }
}

fn sender_beside_tiles(tiles: &[(u32, u32)]) -> String {
    let image = RgbImage::from_fn(300, 100, |x, y| {
        if (4..20).contains(&x) && tiles.iter().any(|&(top, h)| (top..top + h).contains(&y)) {
            Rgb([60, y as u8, 128])
        } else if (30..205).contains(&x) && (40..80).contains(&y) {
            Rgb([220; 3])
        } else {
            Rgb(BG)
        }
    });
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 100,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background: BG,
    };
    let rows = [([35, 47, 198, 69], QUESTION.into(), 0.99)];
    parse_rows(&image, &layout, &rows, &mut |_| Some(vec![]), None, 0)
        .unwrap()
        .messages
        .into_iter()
        .find(|m| m.text == QUESTION)
        .unwrap()
        .sender
}

#[test]
fn fs_read_052_rejects_a_non_square_avatar() {
    assert!(sender_beside_tiles(&[(33, 16)]).starts_with("wx-blank-"));
    assert_eq!(sender_beside_tiles(&[(33, 7)]), "");
}

#[test]
fn fs_read_052_rejects_two_avatars_for_one_bubble() {
    // Both 16px squares individually fit this bubble, with one clear row between them.
    let upper = (16, 16);
    let lower = (33, 16);
    assert!(sender_beside_tiles(&[upper]).starts_with("wx-blank-"));
    assert!(sender_beside_tiles(&[lower]).starts_with("wx-blank-"));
    assert_eq!(sender_beside_tiles(&[upper, lower]), "");
}

#[test]
fn fs_read_052_blank_sender() {
    let a = frame(16, Some(81), "@微信", "");
    let same = frame(64, Some(81), "＠微信", "");
    let other = frame(40, Some(135), "@微信", "");
    let empty = frame(40, Some(81), "", "");
    let id = a["sender"].as_str().unwrap();
    assert!(id.starts_with("wx-blank-"), "{a}");
    assert_eq!(a["sender"], same["sender"]);
    assert_eq!(a["sender"], empty["sender"]);
    let unread_line = fixture(20, Some(81), "", "", true, false, 0);
    assert_eq!(unread_line["sender"], a["sender"]);
    assert_ne!(a["sender"], other["sender"]);
    assert_ne!(other["sender"], "");
    let picture = fixture(20, Some(81), "@微信", "", false, true, 0);
    assert_eq!(picture["sender"], a["sender"]);
    let separate = fixture(20, Some(81), "@微信", "", false, false, 20);
    assert_eq!(separate["sender"], a["sender"]);
    let unread_symbol = fixture(20, Some(81), "@微信", "", true, false, 0);
    assert_eq!(unread_symbol["sender"], "");
    let visual = fixture(20, None, "@微信", "", true, false, 0);
    assert!(visual["sender"].as_str().unwrap().starts_with("wx-visual-"));
    assert_eq!(frame(0, Some(81), "@微信", "")["sender"], "");
    assert_eq!(frame(16, None, "@微信", "")["sender"], "");
    assert_eq!(frame(16, Some(81), "", "可读名")["sender"], "");
    assert_eq!(frame(16, None, "合成甲@微信", "")["sender"], "合成甲");

    let at = "2026-01-01T10:00:00+09:00";
    let mut old = a.clone();
    old["sender"] = json!("");
    let mut next = a.clone();
    next["text"] = json!("另外还有一个问题");
    next["fingerprint"] = next["text"].clone();
    let view = vec![a.clone(), next];
    let old_tail = [old.clone()];
    assert!(fingerprint::same(&view[0], &old, 0.8, 0.88));
    assert_eq!(
        read_anchor::history_anchor(&view, None, &old_tail, at, "", false).0,
        Some(0)
    );
    let mut old_image = picture.clone();
    old_image["id"] = 2.into();
    old_image["sender"] = "".into();
    old_image["fingerprint"] = "1".repeat(256).into();
    let photo_tail = [old_image, old.clone()];
    let with_photo = [a.clone(), picture, view[1].clone()];
    let (index, changes) =
        read_anchor::history_anchor(&with_photo, None, &photo_tail, at, "", false);
    assert_eq!(index, Some(1));
    assert_eq!(changes.reloaded[0].0, 2);
    let saved = state::captured(&old_tail, at, &[]);
    let obs = state::observations(&view, at, 0);
    assert_eq!(locator::match_sequence(&obs, &saved, "")[0]["boundary"], 0);

    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(home.path());
    settings.values["staff_names"] = json!(["blank", "助教"]);
    settings.values["local_intent_enabled"] = false.into();
    assert!(!reader_roles::is_staff(&settings, id));
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let msgs = [a, empty, other, old.clone(), old.clone(), old.clone(), old];
    let mut evidence = Evidence::default();
    reader_data::ingest(
        store.connection_mut(),
        &mut Default::default(),
        &settings,
        "合成群",
        &msgs,
        false,
        at,
        100.,
        &mut evidence,
        &mut Default::default(),
    )
    .unwrap();
    assert_eq!(
        evidence.0.iter().map(|e| e.0).collect::<Vec<_>>(),
        [3, 4, 5]
    );
    let db = store.connection();
    let qids: Vec<i64> = db
        .prepare("SELECT question_id FROM messages WHERE role='student' ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(qids.len(), 3);
    assert_eq!(qids[0], qids[1]);
    assert_ne!(qids[0], qids[2]);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM messages WHERE role='unattributed'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        4
    );
}

// FS-READ-157 (AA-172): the first message under a nickname the parser could not read
// keeps its frame for offline reading; later ones and read names do not.
#[test]
fn fs_read_157_unread_nickname_keeps_its_first_frame() {
    let visual = fixture(20, None, "@微信", "", true, false, 0);
    let id = visual["sender"].as_str().unwrap().to_owned();
    assert!(id.starts_with("wx-visual-"));
    let mut second = visual.clone();
    second["text"] = json!("另外还有一个问题");
    second["fingerprint"] = second["text"].clone();
    let named = frame(16, None, "合成甲@微信", "");
    assert_eq!(named["sender"], "合成甲");
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(home.path());
    settings.values["local_intent_enabled"] = false.into();
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let mut evidence = Evidence::default();
    let at = "2026-01-01T10:00:00+09:00";
    reader_data::ingest(
        store.connection_mut(),
        &mut Default::default(),
        &settings,
        "合成群",
        &[visual, second, named],
        false,
        at,
        100.,
        &mut evidence,
        &mut Default::default(),
    )
    .unwrap();
    assert!(evidence.0.is_empty());
    assert_eq!(evidence.1.iter().map(|e| e.0).collect::<Vec<_>>(), [0]);
    let first: i64 = store
        .connection()
        .query_row("SELECT min(id) FROM messages WHERE sender=?", [&id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(evidence.1[0].1, first);
}
