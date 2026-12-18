#![cfg(all(windows, feature = "native-ocr"))]

use answer_autopilot::cursor::{
    chat::{ParsedChat, Row, parse_rows},
    controls::{Layout, Rect},
};
use image::{Rgb, RgbImage};

#[path = "pinned_chat/blank_nickname.rs"]
mod blank_nickname;
#[path = "pinned_chat/photo_echo.rs"]
mod photo_echo;

#[test]
fn fs_read_061_v6_document_boundary_does_not_reopen_or_skip_a_file() {
    use answer_autopilot::cursor::{read_anchor, state};
    use serde_json::Value;

    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 760,
            bottom: 350,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(760, 350, Rgb(background));
    for (top, bottom) in [(16, 56), (76, 156), (176, 256), (276, 316)] {
        for y in top..bottom {
            for x in 18..270 {
                frame.put_pixel(x, y, Rgb([226; 3]));
            }
        }
    }
    let parse = |previous, first: &str, second: &str| {
        let rows = [
            ([28, 22, 154, 45], "请看这份练习".into(), 0.99),
            ([30, 86, 205, 108], first.to_string(), 0.99),
            ([30, 117, 105, 140], "37.8K".into(), 0.99),
            ([30, 186, 205, 208], second.to_string(), 0.99),
            ([30, 217, 105, 240], "37.8K".into(), 0.99),
            ([28, 282, 154, 305], "请讲第二题".into(), 0.99),
        ];
        parse_rows(&frame, &layout, &rows, &mut |_| None, None, previous)
            .unwrap()
            .messages
            .iter()
            .map(|m| {
                let mut record = m.record();
                record["sender"] = "合成同学".into();
                record
            })
            .collect::<Vec<_>>()
    };
    let legacy = parse(0, "练习.doc", "练习.doc");
    assert_eq!(legacy.len(), 4);
    let tail = [legacy[1].clone(), legacy[0].clone()];
    let boundary = |view: &[Value]| {
        read_anchor::history_anchor(
            view,
            Some(&tail),
            &tail,
            "2026-11-01T12:00:00+09:00",
            "",
            false,
        )
        .0
    };
    let upgraded = parse(6, "练习.doc.docx", "另册.docx");
    assert_eq!(boundary(&upgraded), Some(1));
    assert_eq!(upgraded[1]["extra"]["file"]["name"], "练习.doc.docx");
    assert_eq!(upgraded[1]["fingerprint"], "练习docdocx378k");
    assert_eq!(upgraded[2]["extra"]["file"]["name"], "另册.docx");
    assert!(
        upgraded[2]["extra"]
            .get("previous_text_fingerprint")
            .is_none()
    );
    // A genuine .doc immediately before a new .doc.docx is still the boundary.
    let two = parse(6, "练习.doc", "练习.doc.docx");
    assert_eq!(boundary(&two), Some(1));
    // If v6 saw both cards, it saved the same short key twice.
    let both = [legacy[2].clone(), legacy[1].clone(), legacy[0].clone()];
    assert_eq!(
        read_anchor::history_anchor(
            &two,
            Some(&both),
            &both,
            "2026-11-01T12:00:00+09:00",
            "",
            false,
        )
        .0,
        Some(2)
    );
    let repeated = [legacy[1].clone(), legacy[0].clone(), upgraded[1].clone()];
    let time = serde_json::json!({"side":"center","kind":"text","text":"12:00","seen_at":"2026-11-01T12:00:00+09:00"});
    let mut spaced = both.to_vec();
    spaced.insert(1, time.clone());
    let mut spaced_view = two.clone();
    spaced_view.insert(2, time);
    assert_eq!(
        read_anchor::history_anchor(
            &spaced_view,
            Some(&spaced),
            &spaced,
            "2026-11-01T12:01:00+09:00",
            "",
            false
        )
        .0,
        Some(3)
    );
    assert_ne!(boundary(&repeated), Some(2));
    let mut other = upgraded.clone();
    other[1]["sender"] = "另一名学生".into();
    other[1]["extra"]["sender_verified_overlap"] = true.into();
    assert_eq!(boundary(&other), None);
    let mut clipped = upgraded.clone();
    clipped[1]["sender_cut"] = true.into();
    assert_eq!(boundary(&clipped), None);
    let rejected = parse(6, "练习.doc.docx.bak", "另册.docx");
    assert!(rejected[1]["extra"].get("file").is_none());
    assert_eq!(boundary(&rejected), Some(1));
    let current = parse(0, "练习.doc.docx", "另册.docx");
    assert!(current[1]["extra"].get("previous_observations").is_none());
    assert!(
        current[1]["extra"]
            .get("previous_text_fingerprint")
            .is_none()
    );
    assert_eq!(boundary(&current), None);
    assert_eq!(state::PARSER_VERSION, 10);
}

#[test]
fn fs_read_064_photo_upgraded_from_text_does_not_reopen_the_question() {
    use answer_autopilot::cursor::read_anchor::history_anchor;
    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 620,
            bottom: 354,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(620, 354, Rgb(background));
    for (start, end) in [(12, 52), (72, 277), (300, 340)] {
        for y in start..end {
            for x in 20..148 {
                frame.put_pixel(x, y, Rgb(if y == 128 { [45; 3] } else { [218; 3] }));
            }
        }
    }
    let rows = [
        ([25, 19, 128, 47], "再看下一篇".into(), 0.99),
        (
            [26, 113, 137, 134],
            "What is the main idea of this passage".into(),
            0.99,
        ),
        ([30, 308, 139, 333], "还有这道题".into(), 0.99),
    ];
    let read = |previous, matched| {
        parse_rows(
            &frame,
            &layout,
            &rows,
            &mut |_| None,
            Some(&mut |im| matched && im.dimensions() == (128, 205)),
            previous,
        )
        .unwrap()
        .messages
        .iter()
        .map(|m| {
            let mut r = m.record();
            r["sender"] = "合成同学".into();
            r
        })
        .collect::<Vec<_>>()
    };
    let old = read(0, false);
    let mut view = read(6, true);
    assert_eq!(old[1]["kind"], "text");
    assert_eq!(view[1]["kind"], "image");
    assert_eq!(view[1]["text"], "");
    assert_eq!(
        view[1]["extra"]["previous_text_fingerprint"],
        old[1]["fingerprint"]
    );
    let tail = [old[1].clone(), old[0].clone()];
    let find = |v: &[serde_json::Value]| {
        history_anchor(
            v,
            Some(&tail),
            &tail,
            "2026-11-01T12:01:00+09:00",
            "",
            false,
        )
        .0
    };
    assert_eq!(find(&view), Some(1));
    // Two different pages may have identical OCR headings. Only the first
    // one can be the single saved text bubble.
    let mut next_page = view[1].clone();
    next_page["fingerprint"] = "1".repeat(256).into();
    let repeated = [view[1].clone(), view[0].clone(), next_page];
    assert_ne!(find(&repeated), Some(2));
    view[1]["sender"] = "另一名同学".into();
    assert_eq!(find(&view), None);
    assert_eq!(find(&read(0, true)), None);
}

#[test]
fn fs_read_163_a_strip_stored_as_text_keeps_its_place_once_it_is_read_as_a_picture() {
    use answer_autopilot::cursor::read_anchor::history_anchor;
    // Parser v9 could not match a one-line strip to its original and stored the
    // recognised fragments as a text bubble. V10 reads the same bubble as a picture.
    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 620,
            bottom: 354,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(620, 354, Rgb(background));
    for (start, end, right) in [(12, 52, 148), (72, 120, 280), (300, 340, 148)] {
        for y in start..end {
            for x in 20..right {
                frame.put_pixel(x, y, Rgb(if y == 96 { [45; 3] } else { [218; 3] }));
            }
        }
    }
    let rows = [
        ([25, 19, 128, 47], "再看下一篇".into(), 0.99),
        ([26, 85, 250, 106], "one line of the passage".into(), 0.99),
        ([30, 308, 139, 333], "还有这道题".into(), 0.99),
    ];
    let read = |previous, matched| {
        parse_rows(
            &frame,
            &layout,
            &rows,
            &mut |_| None,
            Some(&mut |im| matched && im.dimensions() == (260, 48)),
            previous,
        )
        .unwrap()
        .messages
        .iter()
        .map(|m| {
            let mut r = m.record();
            r["sender"] = "合成同学".into();
            r
        })
        .collect::<Vec<_>>()
    };
    let old = read(0, false);
    let view = read(9, true);
    assert_eq!((&old[1]["kind"], &view[1]["kind"]), (&"text".into(), &"image".into()));
    assert_eq!(view[1]["extra"]["previous_text_fingerprint"], old[1]["fingerprint"]);
    let tail = [old[1].clone(), old[0].clone()];
    let find = |v: &[serde_json::Value]| {
        history_anchor(v, Some(&tail), &tail, "2026-11-01T12:01:00+09:00", "", false).0
    };
    // The read position saved on the text bubble is found on the picture.
    assert_eq!(find(&view), Some(1));
    // A position saved by the current parser carries no former reading.
    assert!(read(0, true)[1]["extra"].get("previous_text_fingerprint").is_none());
    assert_eq!(find(&read(0, true)), None);
}

#[test]
fn fs_read_007_pinned_notice_is_not_a_chat_bubble() {
    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 35,
            top: 105,
            right: 335,
            bottom: 305,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(300, 200, Rgb(background));
    for y in 6..60 {
        for x in 1..299 {
            frame.put_pixel(x, y, Rgb([220, 235, 253]));
        }
    }
    // A real left-side message starts immediately below the fixed header.
    for y in 60..102 {
        for x in 18..150 {
            frame.put_pixel(x, y, Rgb([226, 226, 226]));
        }
    }
    let notice = ([23, 13, 98, 28], "管理员置顶了".to_string(), 0.98);
    let question = ([25, 72, 138, 88], "请讲第十二题".to_string(), 0.98);
    let read = |frame: &RgbImage, rows: &[Row]| {
        parse_rows(frame, &layout, rows, &mut |_| None, None, 0).unwrap()
    };
    let parsed = read(&frame, &[notice.clone(), question.clone()]);
    assert_eq!(parsed.chat.top, layout.chat.top + 60);
    assert_eq!(parsed.chat.bottom, layout.chat.bottom);
    let messages = parsed.messages;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, question.1);
    assert_eq!(messages[0].bounds[1], layout.chat.top + 60);
    assert!(messages[0].cut);

    // The same words in an ordinary chat bubble remain visible.
    let mut normal = RgbImage::from_pixel(300, 200, Rgb(background));
    for y in 6..45 {
        for x in 18..150 {
            normal.put_pixel(x, y, Rgb([226, 226, 226]));
        }
    }
    let parsed = read(&normal, std::slice::from_ref(&notice));
    assert_eq!(parsed.chat, layout.chat);
    assert!(parsed.messages.iter().any(|m| m.text == notice.1));
}

fn notice_bar(y: u32) -> &'static [[u8; 3]] {
    match y {
        17 => &[[141, 187, 247], [62, 141, 242], [113, 171, 245], [209, 229, 252]],
        18 => &[[59, 139, 241], [39, 126, 240], [50, 133, 241], [202, 224, 252]],
        19..=54 => &[[56, 137, 241], [38, 126, 240], [38, 126, 240], [201, 223, 252]],
        55 => &[[56, 137, 241], [38, 126, 240], [47, 131, 240], [202, 224, 252]],
        56 => &[[125, 178, 246], [54, 136, 240], [118, 173, 245], [210, 229, 252]],
        57 => &[[216, 233, 253], [213, 231, 252], [216, 232, 253], [220, 235, 253]],
        _ => &[],
    }
}

fn accented_notice_page(
    scroll: u32,
    right_bar: bool,
    bar: fn(u32) -> &'static [[u8; 3]],
) -> (RgbImage, Rect, ParsedChat) {
    let background = [245, 247, 250];
    let chat = Rect {
        left: 0,
        top: 0,
        right: 1550,
        bottom: 1024,
    };
    let layout = Layout {
        chat,
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(1550, 1024, Rgb(background));
    for (top, bottom, width) in [(25, 210, 312), (255, 437, 296), (482, 640, 324)] {
        for y in top..bottom {
            for x in 32..width {
                let v = 35 + ((y * 73 + x / 31 * 17) % 151) as u8;
                frame.put_pixel(x, y + scroll, Rgb([v; 3]));
            }
        }
    }
    for y in 685..729 {
        for x in 32..351 {
            frame.put_pixel(x, y + scroll, Rgb([226; 3]));
        }
    }
    for y in 5..=69 {
        let fill = if y == 5 { [221, 235, 253] } else { [220, 235, 253] };
        for x in 5..1545 {
            frame.put_pixel(x, y, Rgb(fill));
        }
    }
    for y in 17..=57 {
        for (offset, &rgb) in bar(y).iter().enumerate() {
            let x = 13 + offset as u32;
            frame.put_pixel(if right_bar { 1549 - x } else { x }, y, Rgb(rgb));
        }
    }
    for d in 0..9 {
        frame.put_pixel(1518 + d, 31 + d, Rgb([106; 3]));
        frame.put_pixel(1526 - d, 31 + d, Rgb([106; 3]));
    }
    let dy = scroll as i32;
    let rows = [
        ([34, 16, 406, 33], "值日员置顶了".into(), 0.99),
        ([32, 40, 288, 59], "本周练习安排见此处".into(), 0.99),
        ([1518, 31, 1527, 40], "×".into(), 0.99),
        (
            [45, 696 + dy, 333, 717 + dy],
            "请讲解这组练习中的难题".into(),
            0.99,
        ),
    ];
    let parsed = parse_rows(&frame, &layout, &rows, &mut |_| None, None, 0).unwrap();
    (frame, chat, parsed)
}

#[test]
fn fs_read_049_accented_notice_exposes_cut_photo() {
    let bar: fn(u32) -> &'static [[u8; 3]] = notice_bar;
    for (right_bar, bar) in [(false, bar), (true, bar), (false, |_| &[[0, 0, 255]; 4])] {
        let (_, _, parsed) = accented_notice_page(0, right_bar, bar);
        assert_eq!(parsed.chat.top, 70);
        let messages = parsed.messages;
        assert_eq!(
            messages.iter().map(|m| m.kind).collect::<Vec<_>>(),
            ["image", "image", "image", "text"]
        );
        assert_eq!(messages[0].bounds[1], 70);
        assert!(messages[0].cut);
        assert_eq!(messages[3].text, "请讲解这组练习中的难题");
    }
    // A 16-pixel strip exceeds the 15-pixel allowance at this width.
    let (_, chat, wide) = accented_notice_page(0, false, |_| &[[38, 126, 240]; 16]);
    assert_eq!(wide.chat, chat);
}

#[test]
fn fs_read_049_accented_notice_history_joins_both_pages() {
    use answer_autopilot::cursor::reader::sequence::{fresh_join, history_page, wrap_viewport};

    let (bottom, chat, latest) = accented_notice_page(0, false, notice_bar);
    let (up, _, previous) = accented_notice_page(80, false, notice_bar);
    let bottom_view = (&bottom, chat, latest.chat);
    let latest = wrap_viewport(latest.messages, 0, bottom_view);
    let (older, shift) = history_page(
        previous.messages,
        1,
        bottom_view,
        (&up, chat, previous.chat),
    );
    assert_eq!(shift, Some(80));
    let joined = fresh_join(older, &latest, &latest, shift).unwrap();
    assert_eq!(
        joined.iter().map(|m| m.kind).collect::<Vec<_>>(),
        ["image", "image", "image", "text"]
    );
    assert!(joined.iter().all(|m| !m.cut));
    assert_eq!(joined[0].bounds[1], 105);
}

#[test]
fn v4_cache_matched_strip_preserves_only_its_former_text_boundary() {
    use answer_autopilot::cursor::{read_anchor, state::PARSER_VERSION};
    use serde_json::json;

    assert_eq!(PARSER_VERSION, 10);
    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 40,
            top: 105,
            right: 440,
            bottom: 370,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(400, 265, Rgb(background));
    for y in 40..88 {
        for x in 20..280 {
            frame.put_pixel(x, y, Rgb([218, 218, 218]));
        }
    }
    for x in 36..84 {
        frame.put_pixel(x, 58, Rgb([30, 30, 30]));
    }
    for y in 168..204 {
        for x in 20..150 {
            frame.put_pixel(x, y, Rgb([222, 222, 222]));
        }
    }
    let rows = [
        (
            [25, 49, 232, 70],
            "An example of a passage in the strip".into(),
            0.99,
        ),
        ([28, 174, 138, 190], "请讲这篇阅读的新题".into(), 0.99),
    ];
    let read = |previous, hit| {
        parse_rows(
            &frame,
            &layout,
            &rows,
            &mut |_| None,
            Some(&mut |im| hit && im.width() == 260 && im.height() == 48),
            previous,
        )
        .unwrap()
        .messages
        .iter()
        .map(|m| m.record())
        .collect::<Vec<_>>()
    };
    let old = read(0, false);
    let new = read(4, true);
    assert_eq!(old.len(), 2);
    assert_eq!(new.len(), 2);
    assert_eq!(old[0]["kind"], "text");
    assert_eq!(new[0]["kind"], "image");
    assert_eq!(new[0]["extra"]["previous_observations"], json!([old[0]]));
    assert!(new[1]["extra"].get("previous_observations").is_none());
    assert!(
        read(0, true)[0]["extra"]
            .get("previous_observations")
            .is_none()
    );
    let anchor = |view: &[serde_json::Value], tail: &serde_json::Value| {
        read_anchor::anchor(
            view,
            std::slice::from_ref(tail),
            "2026-12-02T20:00:00+09:00",
            "",
            true,
            false,
            &mut Default::default(),
        )
    };
    assert_eq!(anchor(&new[..1], &old[0]), Some(0));
    assert_eq!(anchor(&new, &old[0]), Some(0));
    assert_eq!(anchor(&new[..1], &old[1]), None);
    assert_eq!(anchor(&[new[0].clone(), old[0].clone()], &old[0]), Some(0));
    let mut alternate = old[0].clone();
    alternate["text"] = json!("independent OCR orientation result");
    alternate["fingerprint"] = json!("independentocrorientationresult");
    let mut strip = new[0].clone();
    strip["extra"]["previous_upright_observations"] = json!([alternate]);
    assert_eq!(anchor(std::slice::from_ref(&strip), &alternate), Some(0));
    assert_eq!(
        read_anchor::anchor(
            &[strip],
            &[alternate, old[0].clone()],
            "2026-12-02T20:00:00+09:00",
            "",
            false,
            true,
            &mut Default::default()
        ),
        None
    );
}

#[test]
fn fs_read_057_transcription_status_does_not_turn_duration_into_a_question() {
    use answer_autopilot::intake_text::question_numbers;

    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 360,
            bottom: 200,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    let mut frame = RgbImage::from_pixel(360, 200, Rgb(background));
    for y in 40..98 {
        for x in 18..190 {
            frame.put_pixel(x, y, Rgb([226, 226, 226]));
        }
    }
    let read = |first: &str| {
        let rows: [Row; 2] = [
            ([25, 45, 150, 60], first.into(), 0.98),
            ([25, 71, 155, 89], "请讲第25题".into(), 0.98),
        ];
        let parsed = parse_rows(&frame, &layout, &rows, &mut |_| None, None, 0).unwrap();
        assert_eq!(parsed.messages.len(), 1);
        parsed.messages[0].text.clone()
    };
    for status in ["））12'转换完成", "转换完成 12″", "12’ 转换完成", "12'"] {
        let text = read(status);
        assert_eq!(text, "请讲第25题");
        assert_eq!(question_numbers(&text).unwrap(), [25].into());
    }
    // A short, unmarked number could itself be the student's request.
    for genuine in ["12", "12转换完成", "第12题转换完成"] {
        assert_eq!(question_numbers(&read(genuine)).unwrap(), [12, 25].into());
    }
}

#[test]
fn fs_read_022_bordered_record_card_reads_title_first_on_every_view() {
    use answer_autopilot::cursor::fingerprint::text_key;

    let background = [245, 247, 250];
    let layout = Layout {
        chat: Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 200,
        },
        header: Rect::default(),
        sidebar: Rect::default(),
        composer: Rect::default(),
        background,
    };
    // WeCom 5.0 card: white fill and a 1-px border whose blue channel is 11 off the background,
    // so the two side borders count as ink and join the title and preview lines into one band.
    let mut frame = RgbImage::from_pixel(400, 200, Rgb(background));
    let (l, t, r, b) = (16, 30, 330, 140);
    for y in t..=b {
        for x in l..=r {
            let corner = (x - l).min(r - x) + (y - t).min(b - y) < 3;
            if corner {
                continue;
            }
            let edge = x == l || x == r || y == t || y == b;
            let colour = if edge {
                [237, 238, 239]
            } else {
                [255, 255, 255]
            };
            frame.put_pixel(x, y, Rgb(colour));
        }
    }
    let lines = [
        (42, "助教甲的聊天记录", [40, 40, 40]),
        (66, "助教甲:[图片]", [169, 172, 175]),
        (88, "助教甲:[图片]", [169, 172, 175]),
        (110, "助教甲:老师，这两篇...", [169, 172, 175]),
    ];
    for (top, _, ink) in lines {
        for y in top + 2..top + 13 {
            for x in 32..200 {
                if x % 3 != 0 {
                    frame.put_pixel(x, y, Rgb(ink));
                }
            }
        }
    }
    // OCR boxes jitter by a pixel between reads: the title may start just left or just right of
    // the preview lines. Both views must give the same card, title first.
    let read = |title_x: i32| {
        let rows: Vec<Row> = lines
            .iter()
            .enumerate()
            .map(|(i, &(top, text, _))| {
                let x = if i == 0 { title_x } else { 31 };
                let top = top as i32;
                ([x, top, 200, top + 15], text.to_string(), 0.98)
            })
            .collect();
        parse_rows(&frame, &layout, &rows, &mut |_| None, None, 0).unwrap()
    };
    let expected = "助教甲的聊天记录\n助教甲:[图片]\n助教甲:[图片]\n助教甲:老师，这两篇...";
    for title_x in [30, 32] {
        let messages = read(title_x).messages;
        assert_eq!(messages.len(), 1, "title at x={title_x}");
        let card = &messages[0];
        assert_eq!(
            (card.kind, card.side),
            ("record", "left"),
            "title at x={title_x}"
        );
        assert_eq!(card.text, expected, "title at x={title_x}");
        assert_eq!(text_key(&card.text), text_key(expected));
    }
}
