//! Synthetic phone screenshots with flat bands and no OCR body.
use super::*;
use crate::cursor::navigation::BottomEvidence;
use image::Rgb;
const BG: [u8; 3] = [245, 247, 250];
fn scene(header: bool) -> (RgbImage, Layout, Vec<Row>) {
    let mut screen = RgbImage::from_pixel(720, 393, Rgb(BG));
    let mut rows = vec![([16, 28, 106, 44], "学生甲@微信".to_owned(), 0.999)];
    for y in 28..45 {
        for x in (16..108).step_by(3) {
            screen.put_pixel(x, y, Rgb([133; 3]));
        }
    }
    // Dark margins and a pale header all belong to one contiguous tile.
    for y in 59..360 {
        for x in 16..152 {
            let c = if !header {
                if y < 184 { [255; 3] } else { [33; 3] }
            } else if y < 93 {
                if (74..=84).contains(&y) && (20..100).contains(&x) && x % 3 == 0 {
                    [135; 3]
                } else {
                    [255; 3]
                }
            } else {
                let v = 48 + ((x + y * 7) % 110) as u8;
                [v, v, v]
            };
            screen.put_pixel(x, y, Rgb(c));
        }
    }
    if header {
        rows.push(([22, 74, 96, 84], "图内字".into(), 0.999));
    }
    let layout = Layout {
        chat: Rect {
            left: 120,
            top: 100,
            right: 840,
            bottom: 493,
        },
        header: Default::default(),
        sidebar: Default::default(),
        composer: Rect {
            top: 493,
            ..Default::default()
        },
        background: BG,
    };
    (screen, layout, rows)
}
fn parse(screen: &RgbImage, layout: &Layout, rows: &[Row], exact: bool) -> ParsedChat {
    let mut check = |tile: &RgbImage| {
        exact && tile.dimensions() == (136, 301) && tile == &sub(screen, [16, 59, 151, 359])
    };
    parse_rows(screen, layout, rows, &mut |_| None, Some(&mut check), 0).unwrap()
}
#[test]
fn fs_read_135_last_dark_screenshot_without_ocr_needs_original() {
    let (screen, layout, rows) = scene(false);
    let unconfirmed = parse(&screen, &layout, &rows, false);
    assert!(unconfirmed.messages.is_empty());
    let parsed = parse(&screen, &layout, &rows, true);
    let [photo] = parsed.messages.as_slice() else {
        panic!("expected one full image")
    };
    assert_eq!((photo.kind, photo.sender.as_str()), ("image", "学生甲"));
    assert_eq!(photo.bounds, [136, 159, 271, 459]);
    assert_eq!(photo.extra["_cached_photo"], true);
    assert!(photo.record()["extra"].get("_cached_photo").is_none());
    assert!(!photo.cut && !photo.sender_cut);
}
#[test]
fn fs_read_136_same_stable_frame_only_confirms_a_complete_last_photo() {
    let (screen, mut layout, rows) = scene(false);
    let mut p = parse(&screen, &layout, &rows, true);
    let initial = BottomEvidence {
        confirmed: false,
        stable: true,
        jump: false,
        gap: Some(392),
        rounds: 1,
    };
    let result = initial.with_intake_photo("shadow", &p, &layout);
    assert!(result.confirmed);
    assert_eq!(result.gap, Some(34));
    for mode in ["active", "legacy"] {
        assert!(!initial.with_intake_photo(mode, &p, &layout).confirmed);
    }
    for state in [
        BottomEvidence {
            stable: false,
            ..initial
        },
        BottomEvidence {
            jump: true,
            ..initial
        },
        BottomEvidence {
            gap: Some(9),
            ..initial
        },
    ] {
        assert!(!state.with_intake_photo("shadow", &p, &layout).confirmed);
    }
    for gap in [9, 10, 60, 61] {
        layout.composer.top = 459 + gap;
        assert_eq!(
            initial.with_intake_photo("shadow", &p, &layout).confirmed,
            (10..=60).contains(&gap)
        );
    }
    layout.composer.top = 493;
    p.jump = true;
    assert!(!initial.with_intake_photo("shadow", &p, &layout).confirmed);
    p.jump = false;
    let original = p.messages[0].clone();
    for problem in 0..6 {
        p.messages[0] = original.clone();
        let item = &mut p.messages[0];
        match problem {
            0 => item.cut = true,
            1 => item.sender_cut = true,
            2 => item.sender.clear(),
            3 => item.side = "right",
            4 => item.extra = json!({}),
            _ => item.kind = "text",
        }
        assert!(!initial.with_intake_photo("shadow", &p, &layout).confirmed);
    }
}
#[test]
fn fs_read_137_inner_header_is_not_a_sender_when_full_tile_matches() {
    let (screen, layout, rows) = scene(true);
    let before = parse(&screen, &layout, &rows, false);
    assert_eq!(before.messages.len(), 1);
    assert_eq!(before.messages[0].sender, "图内字");
    assert_eq!(before.messages[0].bounds[1], 193);
    let restored = parse(&screen, &layout, &rows, true);
    let [image] = restored.messages.as_slice() else {
        panic!("one complete image")
    };
    assert_eq!(image.sender, "学生甲");
    assert_eq!(image.bounds, [136, 159, 271, 459]);
    assert_eq!(image.thumb.as_ref().unwrap().dimensions(), (136, 301));
    assert_ne!(image.fingerprint, before.messages[0].fingerprint);
    // Two users can submit identical material. Keep the actual outer labels.
    let mut both = RgbImage::from_pixel(720, 786, Rgb(BG));
    image::imageops::replace(&mut both, &screen, 0, 0);
    image::imageops::replace(&mut both, &screen, 0, 393);
    // Alter the second nickname strip too. Identical pixels would correctly
    // be treated as a second OCR reading of the first label.
    for y in 421..438 {
        for x in 16..108 {
            if x % 4 == 0 {
                both.put_pixel(x, y, Rgb([132; 3]));
            } else {
                both.put_pixel(x, y, Rgb(BG));
            }
        }
    }
    let mut pair = rows.clone();
    for ([l, t, r, b], s, c) in rows {
        pair.push(([l, t + 393, r, b + 393], s.replace("学生甲", "学生乙"), c));
    }
    let mut large = layout;
    large.chat.bottom += 393;
    large.composer.top += 393;
    let duo = parse(&both, &large, &pair, true);
    assert_eq!(
        duo.messages
            .iter()
            .map(|m| m.sender.as_str())
            .collect::<Vec<_>>(),
        ["学生甲", "学生乙"]
    );
    assert_eq!(duo.messages[0].fingerprint, duo.messages[1].fingerprint);
}
