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
fn fs_read_122_contractions_are_distinct_but_typographic_apostrophes_are_equivalent() {
    use answer_autopilot::cursor::reader::sequence::wrap;
    let quoted = |y, text: &str| {
        let mut m = message(y, 0, "老师为什么这里不能换这个词呀", "甲");
        m.fingerprint
            .push_str("|前面这段印刷文字相同后面的搭配不一样");
        m.extra = json!({"quote":{"sender":"合成助教","text":format!("前面这段印刷文字相同后面的搭配不一样 {text}")}});
        m
    };
    let previous = wrap(
        vec![message(10, 0, "前面的问题", "乙"), quoted(80, "it's")],
        1,
    );
    for (word, matched) in [
        ("its", false),
        ("it’s", true),
        ("it ’ s", true),
        ("IT'S", true),
    ] {
        let current = wrap(vec![quoted(0, word), message(35, 0, "后面的问题", "丙")], 0);
        assert_eq!(
            fresh_join(previous.clone(), &current, &current, Some(80)).is_some(),
            matched,
            "{word}"
        );
    }
}

#[test]
fn fs_read_120_pinned_quote_conflict_cannot_count_as_an_extra_slot() {
    let (bottom, up) = (frame(40), frame(20));
    let quoted = |start, n| {
        let mut m = message(78, start, "老师这里怎么判断呢", "甲");
        m.fingerprint.push_str("|合成引用前面的相同片段完整");
        m.extra = json!({"quote":{"sender":"合成助教","text":format!("合成引用前面的相同片段完整，第{n}空")}});
        m
    };
    let first = wrap_viewport(
        vec![quoted(40, 12), message(112, 40, "下一个问题", "甲")],
        0,
        (&bottom, CHAT, VISIBLE),
    );
    for i in [11, 12] {
        let (older, shift) = history_page(
            vec![
                message(33, 20, "最早的一个问题", "乙"),
                quoted(20, i),
                message(112, 20, "下一个问题", "甲"),
            ],
            1,
            (&bottom, CHAT, VISIBLE),
            (&up, CHAT, VISIBLE),
        );
        assert_eq!(shift, Some(20));
        let rows = fresh_join(older, &first, &first, shift);
        if i == 11 {
            assert!(
                rows.is_none(),
                "a confirmed conflict must trigger a smaller scroll step"
            );
        } else {
            let rows = rows.unwrap();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0].name(), "乙");
        }
    }
}

#[test]
fn fs_read_116_quoted_prompts_with_the_same_visible_prefix_do_not_join() {
    use answer_autopilot::cursor::{fingerprint::text_key, reader::sequence::wrap};
    let quoted = |y, sender: &str, number| {
        let excerpt = format!("把前面的这句话连起来读就知道空格处的词性了，第{number}空");
        let mut m = message(y, 0, "老师这里怎么判断呢", "甲");
        m.fingerprint = format!(
            "{}|{}",
            text_key(&m.text),
            text_key(&excerpt).chars().take(20).collect::<String>()
        );
        m.extra = json!({"quote":{"sender":sender,"text":excerpt}});
        m
    };
    let older = wrap(
        vec![
            message(10, 0, "请看前面的问题", "乙"),
            quoted(80, "老师甲", 11),
        ],
        1,
    );
    for (name, n, same) in [
        ("老师甲", 12, false),
        ("老师乙", 11, false),
        ("老师甲", 11, true),
    ] {
        let end = wrap(
            vec![quoted(0, name, n), message(35, 0, "我还想问下一题", "丙")],
            0,
        );
        assert_eq!(older[1].fingerprint, end[0].fingerprint);
        assert_eq!(
            join(older.clone(), &end, None).len(),
            if same { 3 } else { 4 }
        );
        let combined = fresh_join(older.clone(), &end, &end, None);
        assert_eq!(combined.is_some(), same);
        if same {
            assert_eq!(combined.unwrap().len(), 3);
        }
        let shifted = fresh_join(older.clone(), &end, &end, Some(80));
        assert!(!matches!(shifted.as_deref(),Some(r) if r.len()==3 && !same));
    }
}

#[test]
fn fs_read_073_partial_ocr_cannot_count_the_same_slots_twice() {
    use answer_autopilot::cursor::reader::sequence::wrap;
    let page = |shift| {
        (0..5)
            .map(|i| message(30 * i + shift, 0, &format!("合成的未读长消息第{i}条"), "甲"))
            .collect::<Vec<_>>()
    };
    let prior = wrap(page(0), 0);
    for omit in [0, 1, 3] {
        let mut older = page(61);
        older.remove(omit);
        assert!(fresh_join(wrap(older, 1), &prior, &prior, Some(61)).is_none());
    }
    let complete = fresh_join(wrap(page(61), 1), &prior, &prior, Some(61)).unwrap();
    assert_eq!(complete.len(), 5);
    let apart = fresh_join(wrap(page(0), 1), &prior, &prior, Some(180)).unwrap();
    assert_eq!(apart.len(), 10);
}

#[test]
fn fs_read_067_unread_overlap_requires_distinct_complete_moving_landmarks() {
    use answer_autopilot::cursor::reader::sequence::wrap;
    let page = |start: i32| {
        (0..7)
            .map(|i| {
                message(
                    20 * i,
                    0,
                    &format!("合成的长段落内容用来区分第{}条消息", start + i),
                    "甲",
                )
            })
            .collect::<Vec<_>>()
    };
    let latest = wrap(page(19), 0);
    let mut all = latest.clone();
    let mut prior = latest.clone();
    for i in 1..=19 {
        let previous = wrap(page(19 - i), i as usize);
        all = fresh_join(previous.clone(), &prior, &all, Some(-1)).unwrap();
        prior = previous;
    }
    assert_eq!(all.len(), 26);
    for (i, row) in all.iter().enumerate() {
        assert_eq!(row.text, format!("合成的长段落内容用来区分第{i}条消息"));
    }
    let reject = |a, b, movement| {
        let now = wrap(b, 0);
        assert!(fresh_join(wrap(a, 1), &now, &now, Some(movement)).is_none());
    };
    reject(page(18), page(19), 0);
    reject(page(18), page(19), -12);
    reject(page(19), page(18), -1);
    reject(page(19), page(19), -1);
    reject(page(13), page(19), -1);
    reject(page(0), page(19), -1);
    for variant in 0..4 {
        let mut previous = page(18);
        match variant {
            0 => previous[4].sender = "乙".into(),
            1 => previous[4].cut = true,
            2 => previous[4].bounds[3] += 9,
            _ => previous[4].text.push('新'),
        }
        reject(previous, page(19), -1);
    }
    let repeats =
        vec![message(4, 0, "同一句话实际被学生重复发送了很多次", "甲"); 7];
    reject(repeats.clone(), repeats, -1);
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
                apart: false,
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

fn synthetic_strip(height: u32) -> RgbImage {
    RgbImage::from_fn(96, height, |x, y| {
        let n = y.wrapping_mul(2_654_435_761) ^ (x / 3).wrapping_mul(374_761_393);
        Rgb([((n ^ (n >> 17)) % 192) as u8; 3])
    })
}

#[test]
fn fs_read_055_animated_patch_and_long_photo_keep_the_measured_overlap() {
    use answer_autopilot::cursor::navigation::content_shift;
    use answer_vision::photo_fragments;

    // Scroll a single tall photo from bottom to top, with a blinking overlay
    // that changes on each capture. Only the actual viewport is passed to the reader.
    let strip = synthetic_strip(1360);
    let view = |top, phase| {
        let mut im = image::imageops::crop_imm(&strip, 0, top, 96, 160).to_image();
        for y in 58..66 {
            for x in 10..18 {
                im.put_pixel(x, y, Rgb([phase; 3]));
            }
        }
        im
    };
    let mut current = view(1200, 0);
    let blink = view(1200, 248);
    assert_eq!(content_shift(&current, CHAT, &blink, CHAT), Some(0));
    let mut position = 1200;
    let mut rescued = 0;
    for i in 1..=15 {
        let prior = view(1200 - i * 80, if i % 2 == 1 { 248 } else { 0 });
        let (_, shift) = history_page(
            vec![],
            i as usize,
            (&current, CHAT, CHAT),
            (&prior, CHAT, CHAT),
        );
        if content_shift(&current, CHAT, &prior, CHAT).is_none() {
            rescued += 1;
        }
        assert_eq!(shift, Some(80));
        position -= shift.unwrap();
        assert!(photo_fragments::score(&prior, &strip).unwrap() > 0.97);
        current = prior;
    }
    assert_eq!(position, 0);
    assert!(rescued > 0, "must exercise the history-only patch check");
    let mut changed = view(80, 248);
    for x in 68..78 {
        for y in 16..26 {
            changed.put_pixel(x, y, Rgb([255; 3]));
        }
    }
    let (_, uncertain) = history_page(vec![], 1, (&changed, CHAT, CHAT), (&current, CHAT, CHAT));
    assert!(uncertain.is_none_or(|shift| shift < 0));
    let blank = RgbImage::from_pixel(96, 160, Rgb([230; 3]));
    assert_eq!(content_shift(&blank, CHAT, &blink, CHAT), None);
    assert_eq!(photo_fragments::score(&blank, &strip).unwrap(), 0.0);
}

#[test]
fn fs_read_056_long_text_distinguishes_scroll_overlap_from_real_repetition() {
    let mut strip = synthetic_strip(240);
    for top in [16, 126] {
        for y in 0..44 {
            for x in 6..90 {
                let v = if (y % 11) < 6 && x % 7 < 4 { 30 } else { 208 };
                strip.put_pixel(x, top + y, Rgb([v; 3]));
            }
        }
    }
    let view = |start| image::imageops::crop_imm(&strip, 0, start, 96, 160).to_image();
    let (latest, overlap, older) = (view(80), view(70), view(0));
    let body =
        "第一段文字是重复出现的题干\n第二段文字解释这句话的语法\n第三段文字继续分析上下文关系";
    for side in ["right", "left"] {
        let row = |y| {
            let mut m = message(y, 0, body, if side == "left" { "同学甲" } else { "" });
            m.side = side;
            m.bounds = [6, y, 89, y + 43];
            m
        };
        let first = wrap_viewport(vec![row(46)], 0, (&latest, CHAT, CHAT));
        for (im, y, shift, count) in [(&overlap, 56, 10, 1), (&older, 16, 80, 2)] {
            let (rows, delta) =
                history_page(vec![row(y)], 1, (&latest, CHAT, CHAT), (im, CHAT, CHAT));
            assert_eq!(delta, Some(shift));
            let fresh = fresh_join(rows.clone(), &first, &first, delta).unwrap();
            for joined in [join(rows, &first, delta), fresh] {
                assert_eq!(joined.len(), count);
                assert!(joined.iter().all(|m| m.text == body && m.side == side));
                if count == 2 {
                    assert_eq!((joined[0].page, joined[1].page), (1, 0));
                }
            }
        }
    }

    // Geometry alone cannot decide whether the text at a changed slot is
    // the same message. A conflict does not invalidate nearby matched rows.
    let collect = |text: &str, name: &str, clipped: bool| {
        let mut newer = message(0, 0, text, name);
        newer.sender_cut = clipped;
        let first = wrap_viewport(
            vec![newer, message(25, 0, "另一条消息", "同学甲")],
            0,
            (&latest, CHAT, CHAT),
        );
        let rows = wrap_viewport(
            vec![
                message(80, 0, body, "同学甲"),
                message(105, 0, "另一条消息", "同学甲"),
            ],
            1,
            (&older, CHAT, CHAT),
        );
        fresh_join(rows, &first, &first, Some(80)).unwrap()
    };
    let different = collect("请讲第39题", "同学甲", false);
    assert_eq!(different.len(), 3);
    assert_eq!(different[1].text, "请讲第39题");
    assert_eq!(different[2].text, "另一条消息");
    let prior = [different[0].clone(), different[2].clone()];
    let next = wrap_viewport(
        vec![
            message(90, 0, body, "同学甲"),
            message(115, 0, "另一条消息", "同学甲"),
        ],
        2,
        (&older, CHAT, CHAT),
    );
    let revisited = fresh_join(next, &prior, &different, Some(10)).unwrap();
    assert_eq!(revisited.len(), 3);
    assert_eq!(revisited[1].text, "请讲第39题");
    assert_eq!(revisited[2].text, "另一条消息");
    let another = collect(body, "同学乙", false);
    assert_eq!(another.len(), 3);
    assert_eq!(another[1].name(), "同学乙");
    assert_eq!(
        collect(&body.replace("语法", "语珐"), "同学甲", false).len(),
        2
    );
    let cropped = collect(body, "甲", true);
    assert_eq!(cropped.len(), 2);
    assert_eq!(cropped[0].name(), "同学甲");
}

#[test]
fn fs_read_164_tall_photos_under_a_pinned_notice_join_on_a_mostly_blank_page() {
    // 27S 3群, 2026-12-18 22:12: three tall photos sent together under the pinned notice were
    // not read for half an hour. Narrow photos on a blank page compare alike at displacements
    // a few pixels apart, so the pixel measurement called every scroll ambiguous; without it a
    // pinned view asked for byte-equal copies, and a photo drawn again never is one.
    use answer_autopilot::cursor::navigation::{content_shift, sparse_content_shift};
    const WIDE: Rect = Rect { left: 0, top: 0, right: 240, bottom: 400 };
    const SEEN: Rect = Rect { top: 30, ..WIDE };
    // Two photos and a line of text, top to bottom: (first row, row after, left, right).
    const BLOCKS: [(i32, i32, i32, i32); 3] = [(60, 200, 8, 24), (230, 370, 8, 28), (400, 416, 8, 60)];
    let screen = |start: i32| {
        RgbImage::from_fn(240, 400, |x, y| {
            let (x, world) = (x as i32, y as i32 - 30 + start);
            let ink = BLOCKS
                .iter()
                .position(|b| y >= 30 && (b.0..b.1).contains(&world) && (b.2..b.3).contains(&x));
            // Each scroll draws the pictures again, one level differently.
            let value = ink.map_or(if y < 30 { 230 } else { 245 }, |n| 40 + (x * 37 + n as i32 * 11 + 11) % 160 + i32::from(start == 50));
            Rgb([value as u8; 3])
        })
    };
    let row = |block: usize, start: i32| {
        let (top, end, left, right) = BLOCKS[block];
        let mut m = message(0, 0, if block == 2 { "老师讲一下这两篇的错题" } else { "" }, "Θ");
        m.bounds = [left, top - start + 30, right - 1, end - start + 29];
        if block < 2 {
            m.kind = "image";
            m.fingerprint = ["10011010", "01100101"][block].repeat(32);
            m.thumb = Some(RgbImage::from_pixel(16, 140, Rgb([60 + 40 * block as u8; 3])));
        }
        m
    };
    // The newest screen cuts the first photo at the notice; one notch up all three rows show;
    // further up the second photo is cut by the bottom edge and the first is the only row.
    let (bottom, up, top) = (screen(110), screen(50), screen(-40));
    let seen = |im: &RgbImage| image::imageops::crop_imm(im, 0, 30, 240, 370).to_image();
    assert_eq!(content_shift(&seen(&bottom), SEEN, &seen(&up), SEEN), None, "the plain measurement is ambiguous here");
    assert_eq!(sparse_content_shift(&seen(&bottom), SEEN, &seen(&up), SEEN), Some(60));
    let latest = wrap_viewport(vec![row(1, 110), row(2, 110)], 0, (&bottom, WIDE, SEEN));
    let (older, shift) = history_page(
        vec![row(0, 50), row(1, 50), row(2, 50)],
        1,
        (&bottom, WIDE, SEEN),
        (&up, WIDE, SEEN),
    );
    assert_eq!(shift, Some(60));
    let boxes = |rows: &[answer_autopilot::cursor::reader::sequence::Bubble]| {
        rows.iter().map(|m| (m.kind, m.bounds[1])).collect::<Vec<_>>()
    };
    let whole = [("image", 40), ("image", 210), ("text", 380)];
    let joined = fresh_join(older.clone(), &latest, &latest, shift).unwrap();
    assert_eq!(boxes(&joined), whole, "each photo once");
    assert_eq!(boxes(&join(older.clone(), &latest, shift)), whole);
    // The screen with a single photo adds nothing and breaks nothing.
    let (single, moved) = history_page(vec![row(0, -40)], 2, (&up, WIDE, SEEN), (&top, WIDE, SEEN));
    assert_eq!(moved, Some(90));
    assert_eq!(fresh_join(single.clone(), &older, &joined, moved).unwrap().len(), 3);
    assert_eq!(join(single.clone(), &joined, moved).len(), 3);

    // Where even that measurement gives nothing, two different rows that moved by the same
    // amount say how far the view went.
    assert_eq!(boxes(&fresh_join(older.clone(), &latest, &latest, None).unwrap()), whole);
    assert_eq!(boxes(&join(older.clone(), &latest, None)), whole);
    // One photo alone does not, and neither do rows that moved by different amounts.
    assert!(fresh_join(single, &older, &joined, None).is_none());
    let mut uneven = row(2, 50);
    uneven.bounds[1] += 20;
    uneven.bounds[3] += 20;
    let (apart, _) = history_page(
        vec![row(0, 50), row(1, 50), uneven],
        1,
        (&bottom, WIDE, SEEN),
        (&up, WIDE, SEEN),
    );
    assert!(fresh_join(apart, &latest, &latest, None).is_none());
    // A text read one character differently on the two screens is paired by no rule of the
    // stitch; taking the displacement from it would leave it in the result twice.
    let mut misread = row(2, 50);
    misread.text = "老师讲一下这两篇的错提".into();
    misread.fingerprint = misread.text.clone();
    let (blurred, _) = history_page(
        vec![row(0, 50), row(1, 50), misread],
        1,
        (&bottom, WIDE, SEEN),
        (&up, WIDE, SEEN),
    );
    assert!(fresh_join(blurred, &latest, &latest, None).is_none());

    // 测试1群, the same three photos in a group without a notice: there the one photo two
    // screens share cannot join them unless the displacement is measured.
    let plain = wrap_viewport(vec![row(1, 110), row(2, 110)], 0, (&bottom, WIDE, WIDE));
    let (older, shift) = history_page(
        vec![row(0, 50), row(1, 50), row(2, 50)],
        1,
        (&bottom, WIDE, WIDE),
        (&up, WIDE, WIDE),
    );
    assert_eq!(shift, Some(60));
    let joined = fresh_join(older.clone(), &plain, &plain, shift).unwrap();
    assert_eq!(boxes(&joined), whole);
    let (single, moved) = history_page(vec![row(0, -40)], 2, (&up, WIDE, WIDE), (&top, WIDE, WIDE));
    assert_eq!(moved, Some(90));
    assert_eq!(fresh_join(single.clone(), &older, &joined, moved).unwrap().len(), 3);
    assert!(fresh_join(single, &older, &joined, None).is_none());
}
