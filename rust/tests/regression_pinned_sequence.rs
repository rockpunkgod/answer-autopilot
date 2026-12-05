#![cfg(all(windows, feature = "native-ocr"))]

use answer_autopilot::cursor::{
    chat::ChatMessage,
    controls::Rect,
    reader::sequence::{fresh_join, history_page, join, wrap_viewport},
};
use image::{Rgb, RgbImage};
use serde_json::json;

const CHAT: Rect = Rect {
    left: 0,
    top: 0,
    right: 96,
    bottom: 160,
};
const VISIBLE: Rect = Rect { top: 20, ..CHAT };

fn frame(start: i32) -> RgbImage {
    RgbImage::from_fn(96, 160, |x, y| {
        let line = y as i32 - VISIBLE.top + start;
        let mut key = (line as u32).wrapping_mul(2_654_435_761) ^ (x / 3).wrapping_mul(374_761_393);
        key ^= key >> 17;
        let value = if y < 20 { 230 } else { (key % 192) as u8 };
        Rgb([value, value, value])
    })
}
fn message(world_y: i32, start: i32, text: &str, sender: &str) -> ChatMessage {
    let y = world_y - start + VISIBLE.top;
    ChatMessage {
        side: "left",
        sender: sender.into(),
        kind: "text",
        text: text.into(),
        bounds: [4, y, 40, y + 8],
        thumb: None,
        fingerprint: text.into(),
        cut: false,
        sender_cut: false,
        extra: json!({}),
    }
}

#[test]
fn pinned_scroll_revisit_keeps_real_repeats_and_new_arrivals() {
    let (bottom, up, back) = (frame(40), frame(20), frame(55));
    let msg = |y, s, t| message(y, s, t, "Θ");
    let first = wrap_viewport(
        vec![
            msg(52, 40, "重复提问"),
            msg(78, 40, "中间消息"),
            msg(112, 40, "下一条消息"),
        ],
        0,
        (&bottom, CHAT, VISIBLE),
    );
    let (older, delta) = history_page(
        vec![
            msg(33, 20, "重复提问"),
            msg(52, 20, "重复提问"),
            msg(78, 20, "中间消息"),
            msg(112, 20, "下一条消息"),
        ],
        1,
        (&bottom, CHAT, VISIBLE),
        (&up, CHAT, VISIBLE),
    );
    assert_eq!(delta, Some(20));
    let all = join(older.clone(), &first, delta);
    assert_eq!(all.len(), 4);
    let (returned, delta) = history_page(
        vec![
            msg(78, 55, "中间消息"),
            msg(112, 55, "下一条消息"),
            msg(166, 55, "新到的消息"),
        ],
        2,
        (&up, CHAT, VISIBLE),
        (&back, CHAT, VISIBLE),
    );
    assert_eq!(delta, Some(-35));
    for result in [
        join(returned.clone(), &all, delta),
        fresh_join(returned, &older, &all, delta).unwrap(),
    ] {
        assert_eq!(
            result.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            [
                "重复提问",
                "重复提问",
                "中间消息",
                "下一条消息",
                "新到的消息"
            ]
        );
    }
}

#[test]
fn pinned_scroll_requires_local_evidence_for_each_author_and_body() {
    let (prior, mut current) = (frame(40), frame(20));
    // A stable landmark shifts, but a second bubble's text actually changed.
    current.put_pixel(12, 79, Rgb([0, 255, 0]));
    let first = wrap_viewport(
        vec![
            message(52, 40, "固定定位消息", "Θ"),
            message(78, 40, "旧消息", "Θ"),
            message(105, 40, "相同的提问", "AΘ"),
        ],
        0,
        (&prior, CHAT, VISIBLE),
    );
    let (other, delta) = history_page(
        vec![
            message(52, 20, "固定定位消息", "Θ"),
            message(78, 20, "新消息", "Θ"),
            message(105, 20, "相同的提问", "Aλ"),
        ],
        1,
        (&prior, CHAT, VISIBLE),
        (&current, CHAT, VISIBLE),
    );
    assert_eq!(delta, Some(20));
    let result = join(other, &first, delta);
    assert_eq!(result.len(), 5);
    assert!(result.iter().any(|r| r.text == "旧消息"));
    assert!(result.iter().any(|r| r.text == "新消息"));
    assert_eq!(result.iter().filter(|r| r.text == "相同的提问").count(), 2);
}

#[test]
fn pinned_neighbor_repairs_the_cut_name_on_the_original_bubble() {
    let (prior, current) = (frame(40), frame(20));
    let mut clipped = message(78, 40, "同一气泡内容", "川");
    clipped.sender_cut = true;
    let first = wrap_viewport(vec![clipped], 0, (&prior, CHAT, VISIBLE));
    let (complete, delta) = history_page(
        vec![message(78, 20, "同一气泡内容", "Θ")],
        1,
        (&prior, CHAT, VISIBLE),
        (&current, CHAT, VISIBLE),
    );
    assert_eq!(join(complete, &first, delta).len(), 1);
    assert_eq!(first[0].record()["sender"], "Θ");
    assert!(!first[0].name_cut());
}

#[test]
fn pinned_scroll_without_measurable_motion_does_not_collapse_a_lone_repeat() {
    let im = RgbImage::from_pixel(96, 160, Rgb([240; 3]));
    let first = wrap_viewport(
        vec![message(52, 40, "重复提问", "Θ")],
        0,
        (&im, CHAT, VISIBLE),
    );
    let (other, delta) = history_page(
        vec![message(90, 40, "重复提问", "Θ")],
        1,
        (&im, CHAT, VISIBLE),
        (&im, CHAT, VISIBLE),
    );
    assert_eq!(delta, None);
    assert!(fresh_join(other.clone(), &first, &first, delta).is_none());
    assert_eq!(join(other, &first, delta).len(), 2);
}

#[test]
fn first_view_recovers_only_the_selected_photo_author_or_preserves_it_unattributed() {
    use answer_autopilot::{
        config::Settings,
        cursor::{
            cases::CaseRecorder,
            delivery::Result,
            navigation::BottomEvidence,
            read_anchor::Changes,
            reader::history::{self, History, Older, Request},
        },
        store::Store,
    };
    use std::path::Path;
    struct Adjacent {
        page: Option<Older>,
        reads: usize,
        restores: usize,
    }
    impl History for Adjacent {
        fn next(&mut self) -> Result<Option<Older>> {
            self.reads += 1;
            Ok(self.page.take())
        }
        fn restore(&mut self) -> Result<()> {
            self.restores += 1;
            Ok(())
        }
        fn clip(&mut self) -> Result<Option<RgbImage>> {
            Ok(None)
        }
        fn cases(&mut self) -> Option<&mut CaseRecorder> {
            None
        }
    }
    let (prior, current) = (frame(40), frame(20));
    let image = |y, author: &str| {
        let mut m = message(110, y, "", author);
        m.kind = "image";
        m.fingerprint = "10011010".repeat(32);
        m.thumb = Some(RgbImage::from_pixel(48, 24, Rgb([42, 63, 84])));
        m
    };
    let temp = tempfile::tempdir().unwrap();
    let settings = Settings::load(temp.path());
    for available in [true, false] {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let mut clipped = image(40, "");
        clipped.sender_cut = true;
        clipped.extra["sender_clipped_by_notice"] = true.into();
        let selected = wrap_viewport(vec![clipped], 0, (&prior, CHAT, VISIBLE));
        let (rows, shift) = history_page(
            vec![message(45, 20, "上一位同学的旧题", "乙"), image(20, "Θ")],
            1,
            (&prior, CHAT, VISIBLE),
            (&current, CHAT, VISIBLE),
        );
        let at = "2026-01-01T12:00:00+09:00";
        let mut history = Adjacent {
            page: available.then(|| Older {
                rows,
                shift,
                at: at.into(),
            }),
            reads: 0,
            restores: 0,
        };
        let r = Request {
            st: &settings,
            group: "合成回归组",
            latest: &selected,
            at,
            epoch: 0.0,
            expected: 0,
            signature: "",
            bottom: BottomEvidence {
                confirmed: true,
                stable: true,
                jump: false,
                gap: None,
                rounds: 1,
            },
            saved: &json!({}),
            previous: 0,
            group_state: &json!({}),
        };
        let (messages, first) = history::view(
            store.connection_mut(),
            &r,
            &mut history,
            &mut Changes::default(),
        )
        .unwrap();
        assert!(first);
        assert_eq!((history.reads, history.restores), (1, 1));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].bounds[1], 90);
        assert_eq!(messages[0].kind, "image");
        assert_eq!(messages[0].thumb, selected[0].thumb);
        assert_eq!(messages[0].name(), if available { "Θ" } else { "" });
        assert_eq!(selected[0].name(), messages[0].name());
    }
}

#[test]
fn fs_read_024_pinned_scroll_keeps_one_copy_of_each_photo() {
    // AA-047, ticket 465: in a group with a pinned notice, scrolling back drew each photo again
    // a pixel differently, and a photo cut by the screen edge never matched its whole copy, so
    // every screen added the same photos once more.
    let photo = |world_y: i32, height: i32, start: i32, hash: &str| {
        let mut m = message(world_y, start, "", "Θ");
        m.kind = "image";
        m.fingerprint = hash.repeat(32);
        m.thumb = Some(RgbImage::from_pixel(48, 24, Rgb([42, 63, 84])));
        m.bounds[3] = m.bounds[1] + height;
        m
    };
    let bottom = frame(40);
    let first = wrap_viewport(
        vec![
            photo(60, 30, 40, "10011010"),
            photo(125, 40, 40, "01100110"),
        ],
        0,
        (&bottom, CHAT, VISIBLE),
    );
    let older = |first_photo_hash: &str| {
        let mut up = frame(20);
        up.put_pixel(10, 70, Rgb([1, 2, 3]));
        let mut cut = photo(125, 40, 20, "01100111");
        cut.bounds[3] = 159;
        cut.cut = true;
        let (rows, delta) = history_page(
            vec![photo(60, 30, 20, first_photo_hash), cut],
            1,
            (&bottom, CHAT, VISIBLE),
            (&up, CHAT, VISIBLE),
        );
        assert_eq!(delta, Some(20));
        join(rows, &first, delta)
    };
    let joined = older("10011010");
    assert_eq!(joined.len(), 2, "each photo once");
    assert!(joined.iter().all(|m| m.kind == "image" && !m.cut));
    // A different picture in the same slot is not taken for the earlier photo.
    assert!(older("01010101").len() > 2);
}
