//! Test-only RGB lines. The first three contain the supplied unscaled 16×26
//! emoji crops between synthetic Han strokes and a printed green WeChat label.
//! The last three contain only text. The reference icons are independent
//! 36×36 bundled templates for the winner and the closest different emoji.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

const LINES: &str = concat!(
    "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",
);
// Unscaled source crops 3–5, padded on the right to 25 pixels.
const TRANSITIONS: &str = concat!(
    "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",
    "QmCC",
);

const ICONS: &str = concat!(
    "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",
);

fn image(data: &str) -> image::DynamicImage {
    image::load_from_memory(&STANDARD.decode(data).unwrap()).unwrap()
}

fn transition_line(lines: &RgbImage, samples: &RgbImage, i: u32, extra: u32) -> RgbImage {
    let bg = [245, 247, 250];
    let mut line = RgbImage::from_pixel(84, 20, Rgb(bg));
    let mut han = image::imageops::crop_imm(lines, 4, 0, 14, 20).to_image();
    let last_stroke = [131, 111, 108][i as usize];
    for y in 0..han.height() {
        if han.get_pixel(13, y).0 != bg {
            han.put_pixel(13, y, Rgb(bg.map(|c| c - last_stroke)));
        }
    }
    image::imageops::replace(&mut line, &han, 1, 0);
    // The reader sees 37×20 pixels before the two-column gap and the green tag at x=39.
    let width = [21, 25, 23][i as usize].min(37 - 15 - extra);
    let mut emoji = image::imageops::crop_imm(samples, 0, i * 26, width, 20).to_image();
    if extra > 0 {
        for x in 0..extra {
            line.put_pixel(15 + x, 9, Rgb(bg.map(|v| v - 19)));
        }
        for y in 16..20 {
            emoji.put_pixel(2, y, Rgb(bg.map(|v| v - 70)));
        }
    }
    image::imageops::replace(&mut line, &emoji, (15 + extra).into(), 0);
    let tag = image::imageops::crop_imm(lines, 36, 0, 45, 20).to_image();
    image::imageops::replace(&mut line, &tag, 39, 0);
    line
}

pub(super) fn check_joined() {
    let lines = image(LINES).to_rgb8();
    let transitions = image(TRANSITIONS).to_rgb8();
    let icons = image(ICONS).to_rgba8();
    let templates: Vec<_> = ["💭", "🗯️"]
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let icon = image::imageops::crop_imm(&icons, i as u32 * 36, 0, 36, 36).to_image();
            emoji_names::Template::new(text.into(), icon, true).unwrap()
        })
        .collect();
    let bg = [245, 247, 250];
    for i in 0..17 {
        let mut line = if i < 6 {
            image::imageops::crop_imm(&lines, 0, i * 26, lines.width(), 26).to_image()
        } else {
            transition_line(&lines, &transitions, (i - 6) % 3, ((i - 6) / 3).min(2))
        };
        if i == 15 {
            // Only two Han columns have deep ink, both entirely below the middle.
            for x in 1..15 {
                for y in 0..20 {
                    if line.get_pixel(x, y).0 != bg {
                        let depth = if (x == 1 || x == 14) && y >= 12 { 90 } else { 48 };
                        line.put_pixel(x, y, Rgb(bg.map(|v| v - depth)));
                    }
                }
            }
        } else if i == 16 {
            // Pale transition immediately beside the fill, including a separate white fleck.
            for y in 10..12 {
                line.put_pixel(16, y, Rgb([255; 3]));
            }
        }
        let bounds = [0, 0, line.width() as i32 - 1, line.height() as i32 - 1];
        let names: &[&str] = match i {
            0..=2 | 6..=8 | 15.. => &["甲C", "甲Q", "甲O", "甲"],
            9..=14 => &["甲Q", "甲"],
            3 => &["小B"],
            4 => &["D的四次方"],
            _ => &["lalimo"],
        };
        let read = |name: &str, han: &str| {
            let text = format!("{name}@微信");
            let rows = [(bounds, text.clone(), 0.99)];
            if i >= 6 {
                assert_eq!(green_wechat_x(&rows, &line, bounds, bg), Some(39));
            }
            line_sender(
                &text,
                &rows,
                &line,
                &line,
                bounds,
                bg,
                false,
                || {
                    assert!(!(3..6).contains(&i), "plain text sent to template matcher");
                    &templates
                },
                &mut |part| {
                    // The best cut may leave pale columns after the 14-column Han glyph.
                    // Check the glyph pixels in the actual padded, tripled OCR input.
                    let left = if i < 6 { 4 } else { 1 };
                    let has_han = part.width() >= (14 + 8) * 3
                        && part.height() == (line.height() + 6) * 3
                        && (0..14).all(|x| (0..line.height()).all(|y| {
                            part.get_pixel((4 + x) * 3 + 1, (3 + y) * 3 + 1)
                                == line.get_pixel(left + x, y)
                        }));
                    has_han.then(|| vec![([0; 4], han.into(), 0.99)])
                },
            )
        };
        for &name in names {
            assert_eq!(
                read(name, "甲"),
                if (3..6).contains(&i) { name } else { "甲💭" },
                "row {i}, OCR {name}"
            );
        }
        if !(3..6).contains(&i) {
            assert_eq!(read("甲Q", "乙"), "甲Q");
        }
        if i < 3 {
            let sample = image::imageops::crop_imm(&line, 18, 0, 16, 26).to_image();
            let rank = emoji_names::closest(&sample, bg, &templates, None);
            assert_eq!(rank[0].0, "💭");
            assert_eq!(rank[1].0, "🗯️");
        }
        if i == 6 {
            let strip = image::imageops::crop_imm(&line, 0, 0, 37, 20).to_image();
            let too_wide = RgbImage::from_fn(38, 20, |x, y| {
                *strip.get_pixel(if x > 16 { x - 1 } else { x }, y)
            });
            let mut too_dark = strip.clone();
            too_dark.put_pixel(16, 10, Rgb([100, 130, 170])); // chromatic fringe, depth 80
            let mut second_fill = strip.clone();
            for y in 10..12 {
                second_fill.put_pixel(16, y, Rgb([255; 3]));
            }
            let mut faint_stroke = strip.clone();
            for y in 0..20 {
                if faint_stroke.get_pixel(14, y).0 != bg {
                    faint_stroke.put_pixel(14, y, Rgb(bg.map(|v| v - 70)));
                }
            }
            // These transition variants used to be rejected before template comparison.
            for variant in [too_wide, too_dark, second_fill, faint_stroke] {
                let marked = emoji_names::candidates(&variant, bg);
                assert!(marked.any());
                assert_eq!(
                    emoji_names::mixed(
                        &variant,
                        bg,
                        &templates,
                        &mut |_| Some("甲".into()),
                        Some(&marked)
                    ),
                    Some("甲💭".into())
                );
            }
        }
    }
}
