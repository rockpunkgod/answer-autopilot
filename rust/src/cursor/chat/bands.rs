use super::{Box4, ChatMessage, Layout, Result, Row, emoji_names, glyphs, region, sub};
use crate::cursor::fingerprint::{read_name, text_key};
use answer_vision::photos::resize_pixels;
use image::{Rgb, RgbImage};
use regex::Regex;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::LazyLock;

#[path = "blank_names.rs"]
mod blank_names;
#[path = "empty_panel.rs"]
mod empty_panel;

pub(super) fn dhash(im: &RgbImage, size: usize) -> String {
    let gray: Vec<_> = im
        .pixels()
        .map(|p| {
            ((19595 * u32::from(p[0]) + 38470 * u32::from(p[1]) + 7471 * u32::from(p[2]) + 32768)
                >> 16) as u8
        })
        .collect();
    resize_pixels(
        &gray,
        im.width() as usize,
        im.height() as usize,
        1,
        size + 1,
        size,
    )
    .chunks_exact(size + 1)
    .flat_map(|row| row.windows(2).map(|p| if p[1] > p[0] { '1' } else { '0' }))
    .collect()
}
fn name_strip(
    im: &RgbImage,
    b: Box4,
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> String {
    if im.width() == 0 || im.height() == 0 {
        return String::new();
    }
    let c = sub(
        im,
        [
            (b[0] - 4).max(0),
            (b[1] - 3).max(0),
            (b[2] + 4).min(im.width() as i32 - 1),
            (b[3] + 3).min(im.height() as i32 - 1),
        ],
    );
    let (w, h) = (c.width() as usize, c.height() as usize);
    let enlarged = RgbImage::from_raw(
        (w * 3) as u32,
        (h * 3) as u32,
        resize_pixels(c.as_raw(), w, h, 3, w * 3, h * 3),
    )
    .unwrap();
    let mut rows = ocr(&enlarged).unwrap_or_default();
    rows.sort_by_key(|r| r.0[0]);
    let name = glyphs::name(&rows.iter().map(|r| r.1.as_str()).collect::<String>());
    if !read_name(&name) || symbol_guess(&name) {
        String::new()
    } else {
        name
    }
}

fn recheck_wechat_name(
    name: &str,
    line: &str,
    region: &RgbImage,
    background: [u8; 3],
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> Option<String> {
    let mut chars = name.chars();
    let first = chars.next()?;
    let last = chars.next()?;
    let badge: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if !('\u{3400}'..='\u{9fff}').contains(&first)
        || !last.is_ascii_alphanumeric()
        || chars.next().is_some()
        || !(badge.ends_with("@微信") || badge.ends_with("＠微信"))
    {
        return None;
    }
    // The same nickname strip can OCR differently with different nearby bubbles.
    let (w, h) = (region.width() + 8, region.height() + 6);
    let mut strip = RgbImage::from_pixel(w, h, Rgb(background));
    image::imageops::replace(&mut strip, region, 4, 3);
    let pixels = resize_pixels(
        strip.as_raw(),
        w as usize,
        h as usize,
        3,
        w as usize * 2,
        h as usize * 2,
    );
    let enlarged = RgbImage::from_raw(w * 2, h * 2, pixels)?;
    let mut rows = ocr(&enlarged)?;
    rows.sort_by_key(|r| r.0[0]);
    let verified: String = rows
        .iter()
        .flat_map(|r| r.1.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    (verified == format!("{first}@微信") || verified == format!("{first}＠微信"))
        .then(|| first.to_string())
}

fn punctuation(c: char) -> bool {
    static PUNCTUATION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{P}\p{Z}\s]$").unwrap());
    PUNCTUATION.is_match(c.encode_utf8(&mut [0; 4]))
}

// Symbol-only OCR guesses ("☁", "①") go through the original unread-name path.
fn symbol_guess(name: &str) -> bool {
    // "①" is numeric to Rust; only letters (Han included) and decimal digits (ASCII or
    // full-width) are read text.
    let read = |c: char| c.is_alphabetic() || c.is_ascii_digit() || ('０'..='９').contains(&c);
    name.chars().any(|c| !(read(c) || punctuation(c))) && !name.chars().any(read)
}

fn label_green(p: &Rgb<u8>) -> bool {
    p[1].saturating_sub(p[0]) > 45 && p[1].saturating_sub(p[2]) > 30
}

// The green "@微信" label spans about 3.25 times its own height (46 and 45
// columns at 14 rows in WeCom 5.0).
const LABEL_SPAN: f32 = 3.25;

// OCR read the nickname and the label as one row ("①.@微信"). The label is the
// green text that ends the line, but its ClearType edges are not green, so it
// is found by its size: from its last green column and its height, the first
// green column near where "@" must start, with a blank gap before it that
// separates it from the nickname.
fn green_label_start(region: &RgbImage, background: [u8; 3]) -> Option<u32> {
    label_near(region, background, estimated_label_start(region, label_green)?)
}

fn label_near(region: &RgbImage, background: [u8; 3], expected: u32) -> Option<u32> {
    let h = region.height();
    let green_column = |x: u32| (0..h).any(|y| label_green(region.get_pixel(x, y)));
    let first = (expected.saturating_sub(3)..=(expected + 3).min(region.width() - 1))
        .find(|&x| green_column(x))?;
    let blank = |x: u32| (0..h).all(|y| super::contrast(region.get_pixel(x, y).0, background) < 18);
    (first >= 3
        && (first.saturating_sub(5)..first)
            .filter(|&x| blank(x))
            .count()
            >= 2)
        .then_some(first)
}

// For reading the nickname only. ClearType can draw the top and bottom rows of
// "信" dark instead of green, so its green rows are two short of its height and
// the label looks seven columns narrower: then measure it by all its strong ink.
// The nickname's pixel signature and the blank-line check keep the green measure,
// so the names saved for those pixels still match.
fn label_start(region: &RgbImage, background: [u8; 3]) -> Option<u32> {
    green_label_start(region, background).or_else(|| {
        let strong = |p: &Rgb<u8>| label_green(p) || super::contrast(p.0, background) >= 40;
        label_near(region, background, estimated_label_start(region, strong)?)
    })
}

fn estimated_label_start(region: &RgbImage, ink: impl Fn(&Rgb<u8>) -> bool) -> Option<u32> {
    let h = region.height();
    let green_column = |x: u32| (0..h).any(|y| ink(region.get_pixel(x, y)));
    let last = (0..region.width()).rev().find(|&x| green_column(x))?;
    // The height of the last glyph ("信") is the label's height.
    let tail = last.saturating_sub(6)..=last;
    let rows: Vec<u32> = (0..h)
        .filter(|&y| tail.clone().any(|x| ink(region.get_pixel(x, y))))
        .collect();
    let height = rows.last()? - rows.first()? + 1;
    let span = (height as f32 * LABEL_SPAN).round() as u32;
    (last + 1).checked_sub(span)
}

// OCR can read the green WeChat label while returning an empty nickname, or
// only a guessed symbol for it ("☁"). Returns where the green label starts.
fn wechat_label_x(
    line: &str,
    rows: &[Row],
    region: &RgbImage,
    bounds: Box4,
    background: [u8; 3],
) -> Option<u32> {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    let guess = compact
        .strip_suffix("@微信")
        .or_else(|| compact.strip_suffix("＠微信"))?;
    if read_name(guess) && !symbol_guess(guess) {
        return None;
    }
    green_wechat_x(rows, region, bounds, background)
}

fn green_wechat_x(rows: &[Row], region: &RgbImage, bounds: Box4, background: [u8; 3]) -> Option<u32> {
    let start = label_row_x(rows, bounds).or_else(|| label_start(region, background))?;
    region
        .enumerate_pixels()
        .filter(|(x, _, p)| *x >= start && label_green(p))
        .map(|(x, _, _)| x)
        .min()
}

fn label_row_x(rows: &[Row], bounds: Box4) -> Option<u32> {
    rows.iter()
        .filter(|(_, text, score)| *score >= 0.4 && text.trim_start().starts_with(['@', '＠']))
        .map(|(b, _, _)| (b[0] - bounds[0]).max(0) as u32)
        .min()
}

// A part of an emoji nickname that is not an emoji ("." in "🌻."), read the way
// name_strip reads a whole name: padded, enlarged, OCR'd. A mark OCR cannot read
// is a full stop when it is a small dot on the baseline.
fn part_text(
    part: &RgbImage,
    background: [u8; 3],
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> Option<String> {
    if part.width() == 0 || part.height() == 0 {
        return None;
    }
    let (w, h) = (part.width() + 8, part.height() + 6);
    let mut strip = RgbImage::from_pixel(w, h, Rgb(background));
    image::imageops::replace(&mut strip, part, 4, 3);
    let pixels = resize_pixels(
        strip.as_raw(),
        w as usize,
        h as usize,
        3,
        w as usize * 3,
        h as usize * 3,
    );
    let enlarged = RgbImage::from_raw(w * 3, h * 3, pixels)?;
    let mut rows = ocr(&enlarged).unwrap_or_default();
    rows.sort_by_key(|r| r.0[0]);
    let read: String = rows
        .iter()
        .filter(|r| r.2 >= 0.5)
        .flat_map(|r| r.1.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    if !read.is_empty() && !symbol_guess(&read) {
        return Some(read);
    }
    let (mut l, mut t, mut r, mut b) = (part.width(), part.height(), 0, 0);
    for (x, y, p) in part.enumerate_pixels() {
        if super::contrast(p.0, background) >= 18 {
            (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
        }
    }
    let side = part.height();
    (r >= l
        && (r - l + 1) * 3 <= side
        && (b - t + 1) * 3 <= side
        && b * 3 >= side * 2
        && (l..=r)
            .all(|x| (t..=b).any(|y| super::contrast(part.get_pixel(x, y).0, background) >= 18)))
    .then(|| ".".to_owned())
}

// Emoji nicknames with other characters ("🌻."): emoji from the templates,
// the rest read by OCR one stretch at a time.
fn mixed_wechat_name<'t>(
    line: &str,
    rows: &[Row],
    region: &RgbImage,
    bounds: Box4,
    background: [u8; 3],
    templates: impl FnOnce() -> &'t [emoji_names::Template],
    ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> Option<String> {
    let label_x = wechat_label_x(line, rows, region, bounds, background)?;
    let width = label_x.saturating_sub(2);
    if width < 4 {
        return None;
    }
    let symbols = image::imageops::crop_imm(region, 0, 0, width, region.height()).to_image();
    emoji_names::read_mixed(&symbols, background, templates(), &mut |part| {
        part_text(part, background, ocr)
    })
}

// Emoji nicknames: read the symbols before the label as the emoji WeCom draws.
// Templates are loaded only once such a line is actually seen.
fn emoji_wechat_name<'t>(
    line: &str,
    rows: &[Row],
    region: &RgbImage,
    bounds: Box4,
    background: [u8; 3],
    templates: impl FnOnce() -> &'t [emoji_names::Template],
) -> Option<String> {
    let label_x = wechat_label_x(line, rows, region, bounds, background)?;
    // Leave out the label's anti-aliased left edge.
    let width = label_x.saturating_sub(2);
    if width < 4 {
        return None;
    }
    let symbols = image::imageops::crop_imm(region, 0, 0, width, region.height()).to_image();
    emoji_names::read(&symbols, background, templates())
}

// Otherwise identify the actual symbol separately from the common label.
fn visual_wechat_name(
    line: &str,
    rows: &[Row],
    region: &RgbImage,
    bounds: Box4,
    background: [u8; 3],
) -> Option<String> {
    let label_x = wechat_label_x(line, rows, region, bounds, background).or_else(|| {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        let guess = compact
            .strip_suffix("@微信")
            .or_else(|| compact.strip_suffix("＠微信"))?;
        if read_name(guess) && !symbol_guess(guess) {
            return None;
        }
        // 灰色标签也可能单独成行。优先按识别框排除公共标签；
        // 只有识别到标签前还有字符时才使用未能拆开的整行。
        label_row_x(rows, bounds).or_else(|| {
            let ink = |p: &Rgb<u8>| super::contrast(p.0, background) >= 18;
            let expected = estimated_label_start(region, ink)?;
            (!guess.is_empty()
                && region
                    .enumerate_pixels()
                    .any(|(x, _, p)| x < expected.saturating_sub(3) && ink(p)))
            .then_some(region.width())
        })
    })?;
    visual_glyph(region, background, label_x)
}

fn visual_glyph(region: &RgbImage, background: [u8; 3], label_x: u32) -> Option<String> {
    let (mut left, mut top, mut right, mut bottom) = (label_x, region.height(), 0, 0);
    let mut pixels = 0;
    for (x, y, p) in region.enumerate_pixels().filter(|(x, _, _)| *x < label_x) {
        if super::contrast(p.0, background) < 18 {
            continue;
        }
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
        pixels += 1;
    }
    if pixels < 20 || right.saturating_sub(left) < 5 || bottom.saturating_sub(top) < 5 {
        return None;
    }
    let glyph = sub(
        region,
        [left as i32, top as i32, right as i32, bottom as i32],
    );
    let mut key = Vec::with_capacity(glyph.as_raw().len() + 8);
    key.extend(glyph.width().to_le_bytes());
    key.extend(glyph.height().to_le_bytes());
    key.extend(glyph.as_raw().iter().map(|p| p / 16));
    Some(crate::cursor::fingerprint::visual_sender(&key))
}

// The sender a nickname line shows, or "" (unattributed) when it cannot be read: OCR's
// reading of the line, the strip OCR'd again, the emoji WeCom draws, emoji mixed with
// other characters, and last a visual identity for a WeChat user's line. OCR's guess at
// an emoji ("①." for an emoji and a full stop) is never a sender: different people's
// emoji come back as the same guessed symbol.
#[allow(clippy::too_many_arguments)]
fn line_sender<'t>(
    text: &str,
    inside: &[Row],
    im: &RgbImage,
    region: &RgbImage,
    bounds: Box4,
    background: [u8; 3],
    cut: bool,
    templates: impl Fn() -> &'t [emoji_names::Template],
    name_ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> String {
    let name = glyphs::name(text);
    let guessed = symbol_guess(&name);
    if read_name(&name) && !guessed {
        if !cut && text.rsplit_once(['@', '＠']).is_some_and(|(_, tag)| {
            tag.chars().filter(|c| !c.is_whitespace()).eq("微信".chars())
        })
            && let Some(x) = green_wechat_x(inside, region, bounds, background)
            && x >= 6
        {
            let strip = image::imageops::crop_imm(region, 0, 0, x - 2, region.height()).to_image();
            let candidates = emoji_names::candidates(&strip, background);
            if candidates.any() {
                let letter = |c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, 'Ａ'..='Ｚ' | 'ａ'..='ｚ' | '０'..='９')
                };
                let single = name.chars().count() == 1 && name.chars().any(letter);
                // "1." for "🐽.": one guessed letter for the emoji, the rest punctuation.
                let one_guess = name.chars().filter(|&c| letter(c)).count() == 1
                    && name.chars().all(|c| letter(c) || punctuation(c));
                let mixed = emoji_names::mixed(&strip, background, templates(), &mut |p| {
                    part_text(p, background, name_ocr)
                }, Some(&candidates));
                if let Some(mixed) = mixed {
                    use crate::cursor::reader_roles::{matches_emoji_read, mention_name};
                    if (one_guess || mention_name(&mixed) != mixed) && matches_emoji_read(&name, &mixed) {
                        return mixed;
                    }
                } else if single && candidates.single_symbol {
                    return visual_glyph(region, background, x).unwrap_or_default();
                }
            }
        }
        if !cut
            && let Some(checked) = recheck_wechat_name(&name, text, region, background, name_ocr)
        {
            return checked;
        }
        return name;
    }
    if cut {
        return name_strip(im, bounds, name_ocr);
    }
    if let Some(name) = emoji_wechat_name(text, inside, region, bounds, background, &templates)
        .or_else(|| {
            mixed_wechat_name(
                text, inside, region, bounds, background, &templates, name_ocr,
            )
        })
    {
        return name;
    }
    let reread = name_strip(im, bounds, name_ocr);
    if !reread.is_empty() {
        return reread;
    }
    visual_wechat_name(text, inside, region, bounds, background).unwrap_or_default()
}

#[cfg(test)]
#[path = "bands/thought_balloon_test.rs"]
mod thought_balloon_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_nickname_uses_the_symbol_and_never_the_common_wechat_label() {
        let background = [243, 246, 251];
        let mut strip = RgbImage::from_pixel(66, 24, Rgb(background));
        let bounds = [14, 40, 79, 63];
        let rows = [([35, 42, 78, 61], "@微信".to_owned(), 0.99)];
        let green = Rgb([22, 160, 71]);
        for y in 4..16 {
            strip.put_pixel(25, y, green);
        }
        assert_eq!(
            visual_wechat_name("@微信", &rows, &strip, bounds, background),
            None
        );

        // A green symbol must not be mistaken for the start of the green label.
        for y in 4..15 {
            for x in 4..13 {
                strip.put_pixel(x, y, green);
            }
        }
        let visual = visual_wechat_name("@微信", &rows, &strip, bounds, background).unwrap();
        assert!(crate::cursor::fingerprint::is_visual_sender(&visual));
        assert_eq!(
            visual_wechat_name("可乐导演@微信", &rows, &strip, bounds, background),
            None
        );
        strip.put_pixel(7, 7, Rgb([68, 20, 170]));
        assert_ne!(
            visual_wechat_name("@微信", &rows, &strip, bounds, background),
            Some(visual)
        );
    }

    #[test]
    fn fs_read_044_badge_only_and_reread() {
        let bg = [245, 245, 245];
        let mut strip = RgbImage::from_pixel(60, 20, Rgb(bg));
        let bounds = [0, 0, 59, 19];
        for y in 4..16 {
            for x in 18..57 {
                strip.put_pixel(x, y, Rgb([90, 90, 90]));
            }
        }
        let badge = [([17, 2, 58, 17], "@微信".to_owned(), 0.95)];
        let sender = |input: &str, second: &str, cut| {
            line_sender(
                input,
                &badge,
                &strip,
                &strip,
                bounds,
                bg,
                cut,
                || &[],
                &mut |_| Some(vec![([0, 0, 1, 1], second.to_owned(), 0.95)]),
            )
        };
        for name in ["小甲", "π", "Q", "3", "１２", "A."] {
            assert_eq!(sender(name, "第二次", false), name);
        }
        for cut in [false, true] {
            assert_eq!(sender("☁", "甲", cut), "甲");
            assert_eq!(sender("①.@微信", "乙@微信", cut), "乙");
            assert_eq!(sender("☁", "①.", cut), "");
        }
        for input in ["@微信", "①.@微信"] {
            assert_eq!(sender(input, "①.", false), "");
        }
        let glued = [([17, 2, 58, 17], "①.@微信".to_owned(), 0.95)];
        assert_eq!(
            visual_wechat_name("①.@微信", &glued, &strip, bounds, bg),
            None
        );
        assert_eq!(
            name_strip(&strip, bounds, &mut |_| Some(vec![(
                [0; 4],
                "①".into(),
                0.95
            )])),
            ""
        );
        for (w, h) in [(0, 0), (0, 8), (8, 0)] {
            let empty = RgbImage::new(w, h);
            assert_eq!(green_label_start(&empty, bg), None);
            assert_eq!(part_text(&empty, bg, &mut |_| None), None);
        }
        // 两个分开的点被局部 OCR 漏掉时，不能一起折成单句点。
        let mut dots = RgbImage::from_pixel(4, 20, Rgb(bg));
        for x in [0, 3] {
            dots.put_pixel(x, 16, Rgb([90, 90, 90]));
        }
        assert_eq!(part_text(&dots, bg, &mut |_| None), None);
    }

    // A synthetic emoji: an orange disc with a blue mark, 36x36 like WeCom's.
    fn symbol() -> image::RgbaImage {
        let mut im = image::RgbaImage::from_pixel(36, 36, image::Rgba([0, 0, 0, 0]));
        for (x, y, p) in im.enumerate_pixels_mut() {
            let (dx, dy) = (x as f32 - 17.5, y as f32 - 17.5);
            if dx * dx + dy * dy <= 256.0 {
                *p = image::Rgba([250, 160, 40, 255]);
            }
            if (8..16).contains(&x) && (20..28).contains(&y) {
                *p = image::Rgba([40, 120, 230, 255]);
            }
        }
        im
    }

    #[test]
    fn fs_read_045_emoji_over_ocr() {
        super::thought_balloon_test::check_joined();
        let bg = [245; 3];
        let mut bubble = symbol();
        for (x, y, p) in bubble.enumerate_pixels_mut() {
            if p[3] != 0 {
                let shade = if (x as i32 - 18).pow(2) + (y as i32 - 18).pow(2) > 170 { 160 } else { 227 };
                *p = image::Rgba([shade, shade, shade, 255]);
            }
        }
        let sun = symbol();
        let templates = [
            emoji_names::Template::new("💭".into(), bubble.clone(), true).unwrap(),
            emoji_names::Template::new("🌞".into(), sun.clone(), true).unwrap(),
        ];
        let strip = |han: bool, glyph: Option<&image::RgbaImage>| {
            let mut im = RgbImage::from_pixel(122, 44, Rgb(bg));
            if han || glyph.is_none() {
                for y in 8..36 {
                    im.put_pixel(5, y, Rgb([55; 3]));
                    im.put_pixel(15, y, Rgb([60; 3]));
                }
                for x in 5..16 { im.put_pixel(x, 17, Rgb([65; 3])); }
            }
            if let Some(g) = glyph {
                for (x, y, p) in g.enumerate_pixels().filter(|(_, _, p)| p[3] > 0) {
                    im.put_pixel(x + if han { 20 } else { 4 }, y + 4, Rgb([p[0], p[1], p[2]]));
                }
            }
            for x in 60..119 {
                for y in 14..32 { im.put_pixel(x, y, Rgb([22, 160, 71])); }
            }
            im
        };
        let read = |name: &str, im: &RgbImage, known: &[emoji_names::Template], part: &str| {
            let text = format!("{name}@微信");
            let bounds = [0, 0, 121, 43];
            line_sender(&text, &[(bounds, text.clone(), 0.99)], im, im, bounds, bg, false,
                || known, &mut |_| Some(vec![([0;4], part.into(), 0.99)]))
        };
        let mixed = strip(true, Some(&bubble));
        for name in ["甲C", "甲Q", "甲"] {
            assert_eq!(read(name, &mixed, &templates, "甲"), "甲💭");
        }
        let small = image::imageops::resize(&mixed, 61, 22, image::imageops::FilterType::Triangle);
        let rows = [([1, 0, 29, 21], "甲C".into(), 0.95), ([30, 0, 60, 21], "@微信".into(), 0.99)];
        assert_eq!(line_sender("甲C @微信", &rows, &small, &small, [0,0,60,21], bg, false,
            || &templates, &mut |_| Some(vec![([0;4], "甲".into(), 0.99)])), "甲💭");
        assert_eq!(read("甲Q", &mixed, &templates, "乙"), "甲Q");
        assert_eq!(read("Q甲", &mixed, &templates, "甲"), "Q甲");
        let black = strip(false, None);
        for name in ["小B", "D的四次方", "lalimo", "Q", "1"] {
            assert_eq!(read(name, &black, &templates, ""), name);
        }
        assert!(!emoji_names::candidates(&sub(&black, [0, 0, 57, 43]), bg).any());
        let mut ring = strip(false, Some(&image::RgbaImage::new(1, 1)));
        for y in 8..36 {
            for x in 6..28 {
                if x == 6 || x == 27 || y == 8 || y == 35 {
                    ring.put_pixel(x, y, Rgb([80;3]));
                }
            }
        }
        ring.put_pixel(7, 15, Rgb([237;3])); // antialiasing next to an otherwise empty counter
        assert_eq!(read("Q", &ring, &[], ""), "Q");
        for (image, emoji) in [(&bubble, "💭"), (&sun, "🌞")] {
            let only = strip(false, Some(image));
            assert_eq!(read("Q", &only, &templates, ""), emoji);
        }
        let mut unknown = strip(false, Some(&bubble));
        unknown.put_pixel(41, 37, Rgb([155;3]));
        let first = read("Ｑ", &unknown, &[], "");
        let second = read("Q", &strip(false, Some(&sun)), &[], "");
        assert_eq!(read("☁", &unknown, &[], ""), first);
        assert!(crate::cursor::fingerprint::is_visual_sender(&first));
        assert!(crate::cursor::fingerprint::is_visual_sender(&second));
        assert_ne!(first, second);
    }

    // AA-174: a nickname of an emoji and a full stop, which OCR reads as "1.", beside
    // a label whose top and bottom rows ClearType drew dark, not green. The label was
    // placed seven columns too far right, so the emoji was never read. A synthetic
    // snout and label on the real line's geometry.
    #[test]
    fn fs_read_158_emoji_and_full_stop_beside_a_dark_edged_label() {
        let bg = [245, 247, 250];
        let mut snout = image::RgbaImage::from_pixel(36, 36, image::Rgba([0, 0, 0, 0]));
        for (x, y, p) in snout.enumerate_pixels_mut() {
            let (dx, dy) = ((x as f32 - 17.5) / 16.0, (y as f32 - 17.5) / 13.0);
            if dx * dx + dy * dy <= 1.0 {
                *p = image::Rgba([232, 130, 150, 255]);
            }
            let nostril = |cx: f32| {
                ((x as f32 - cx) / 3.0).powi(2) + ((y as f32 - 17.5) / 6.0).powi(2) <= 1.0
            };
            if nostril(11.0) || nostril(24.0) {
                *p = image::Rgba([90, 30, 40, 255]);
            }
        }
        let templates = [
            emoji_names::Template::new("🐽".into(), snout.clone(), true).unwrap(),
            emoji_names::Template::new("🌞".into(), symbol(), true).unwrap(),
        ];
        let line = |emoji: bool| {
            let mut region = RgbImage::from_pixel(72, 15, Rgb(bg));
            if emoji {
                // Drawn as WeCom draws an emoji: scaled to the line's height.
                let big = image::imageops::resize(&snout, 60, 60, image::imageops::FilterType::Triangle);
                for (x, y) in (0..15).flat_map(|y| (0..15).map(move |x| (x, y))) {
                    let mut acc = [0f32; 3];
                    for (sx, sy) in (0..4).flat_map(|sy| (0..4).map(move |sx| (sx, sy))) {
                        let p = big.get_pixel(x * 4 + sx, y * 4 + sy).0;
                        let a = f32::from(p[3]) / 255.;
                        for c in 0..3 {
                            acc[c] += f32::from(p[c]) * a + f32::from(bg[c]) * (1. - a);
                        }
                    }
                    region.put_pixel(1 + x, y, Rgb(acc.map(|v| (v / 16.).round() as u8)));
                }
            }
            for (x, y) in [(17, 11), (18, 11), (17, 12), (18, 12)] {
                region.put_pixel(x, y, Rgb([95, 100, 110]));
            }
            // "@微信" in green strokes; its outer columns and its top and bottom rows dark.
            for x in 22..=70 {
                for y in 1..=14 {
                    let edge = x == 22 || x == 70 || y == 1 || y == 14;
                    if edge {
                        region.put_pixel(x, y, Rgb([60, 90, 70]));
                    } else if y % 2 == 0 {
                        region.put_pixel(x, y, Rgb([22, 160, 71]));
                    }
                }
            }
            region
        };
        let read = |region: &RgbImage, ocr: &str| {
            let text = format!("{ocr}@微信");
            let bounds = [0, 0, 71, 14];
            line_sender(&text, &[(bounds, text.clone(), 0.88)], region, region, bounds, bg, false,
                || &templates, &mut |_| None)
        };
        let named = line(true);
        assert_eq!(label_start(&named, bg), Some(23));
        // The pixel signature keeps its old split, so saved names still match.
        assert_eq!(green_label_start(&named, bg), None);
        // OCR guessed one letter for the emoji; the rest must still agree with OCR.
        for ocr in ["1.", "I.", "1"] {
            assert_eq!(read(&named, ocr), if ocr == "1" { "1" } else { "🐽." }, "{ocr}");
        }
        for ocr in ["12.", "1。", "A1."] {
            assert_eq!(read(&named, ocr), ocr);
        }
        // Without an emoji the same line keeps OCR's reading.
        assert_eq!(read(&line(false), "1."), "1.");
    }

    #[test]
    fn fs_read_043_nickname_ocr_glued_to_the_wechat_label_is_still_read() {
        // AA-066: OCR returned "①.@微信" (or ".@微信") as one row for the nickname
        // an emoji and a full stop, so no row started at the label, the label was never found and
        // the message was kept without a sender.
        assert!(symbol_guess("①.") && symbol_guess("☁") && symbol_guess("①"));
        for name in [
            "ξ",
            "学生甲",
            "1",
            "123",
            "１２３",
            ".",
            "",
            "Learner",
            "小明①",
        ] {
            assert!(!symbol_guess(name), "{name}");
        }
        let background = [243, 246, 251];
        let mut strip = RgbImage::from_pixel(110, 44, Rgb(background));
        for (x, y, p) in symbol().enumerate_pixels() {
            if p[3] > 0 {
                strip.put_pixel(4 + x, 4 + y, Rgb([p[0], p[1], p[2]]));
            }
        }
        // A full stop on the baseline touching the emoji's column run.
        for y in 34..38 {
            for x in 38..40 {
                strip.put_pixel(x, y, Rgb([90, 90, 90]));
            }
        }
        // The label: 18 rows high, so about 59 columns wide.
        let green = Rgb([22, 160, 71]);
        for y in 14..32 {
            for x in 46..105 {
                strip.put_pixel(x, y, green);
            }
        }
        let bounds = [0, 0, 109, 43];
        let glued = [([2, 10, 106, 34], "①.@微信".to_owned(), 0.94)];
        assert_eq!(
            wechat_label_x("①.@微信", &glued, &strip, bounds, background),
            Some(46)
        );
        assert_eq!(
            wechat_label_x(".@微信", &glued, &strip, bounds, background),
            Some(46)
        );
        // A name OCR really read keeps the old rule: no label search at all.
        assert_eq!(
            wechat_label_x("ξ@微信", &glued, &strip, bounds, background),
            None
        );
        let known = [emoji_names::Template::new("🌻".into(), symbol(), true).unwrap()];
        // The strict reader declines the dotted name instead of dropping the dot.
        assert_eq!(
            emoji_wechat_name("①.@微信", &glued, &strip, bounds, background, || &known),
            None
        );
        let mut asked = vec![];
        let mut ocr = |im: &RgbImage| {
            asked.push(im.width());
            Some(vec![([0, 0, 1, 1], ".".to_owned(), 0.9)])
        };
        assert_eq!(
            mixed_wechat_name(
                "①.@微信",
                &glued,
                &strip,
                bounds,
                background,
                || &known,
                &mut ocr
            )
            .as_deref(),
            Some("🌻.")
        );
        assert_eq!(asked.len(), 1);
        // OCR that cannot read the dot either: a small dot on the baseline is a full stop.
        let mut blind = |_: &RgbImage| Some(vec![]);
        assert_eq!(
            mixed_wechat_name(
                ".@微信",
                &glued,
                &strip,
                bounds,
                background,
                || &known,
                &mut blind
            )
            .as_deref(),
            Some("🌻.")
        );
        // OCR guessing a symbol for the dot is not a reading of it.
        let mut guess = |_: &RgbImage| Some(vec![([0, 0, 1, 1], "①".to_owned(), 0.9)]);
        assert_eq!(
            mixed_wechat_name(
                ".@微信",
                &glued,
                &strip,
                bounds,
                background,
                || &known,
                &mut guess
            )
            .as_deref(),
            Some("🌻.")
        );
        // An unknown emoji still gives the message a sender: the visual identity.
        let visual = visual_wechat_name("①.@微信", &glued, &strip, bounds, background);
        assert!(visual.is_some_and(|v| crate::cursor::fingerprint::is_visual_sender(&v)));
        // Even when the label cannot be told apart (no green at all).
        let mut grey = strip.clone();
        for y in 14..32 {
            for x in 46..105 {
                grey.put_pixel(x, y, Rgb([120, 120, 120]));
            }
        }
        assert_eq!(
            wechat_label_x("①.@微信", &glued, &grey, bounds, background),
            None
        );
        assert!(
            visual_wechat_name("①.@微信", &glued, &grey, bounds, background)
                .is_some_and(|v| crate::cursor::fingerprint::is_visual_sender(&v))
        );
        assert_eq!(
            visual_wechat_name("学生甲@微信", &glued, &grey, bounds, background),
            None
        );
        // A label far wider than its height (a green nickname ran into it) is not used.
        let mut wide = strip.clone();
        for y in 14..32 {
            for x in 30..46 {
                wide.put_pixel(x, y, green);
            }
        }
        assert_eq!(green_label_start(&wide, background), None);

        // The whole nickname line, as the chat parser resolves it.
        let sender = |text: &str, rows: &[Row], strip: &RgbImage, cut: bool, read: Option<&str>| {
            let mut ocr = |_: &RgbImage| read.map(|t| vec![([0, 0, 1, 1], t.to_owned(), 0.9)]);
            line_sender(
                text,
                rows,
                strip,
                strip,
                bounds,
                background,
                cut,
                || &known,
                &mut ocr,
            )
        };
        // The AA-066 line: OCR glued the guess to the label and cannot read the dot.
        assert_eq!(sender("①.@微信", &glued, &strip, false, None), "🌻.");
        // A full-strip retry can fold the circled glyph to an ordinary digit.
        let mut retry = |im: &RgbImage| {
            let value = if im.width() > 100 { "1@微信" } else { "." };
            Some(vec![([0, 0, 1, 1], value.to_owned(), 0.95)])
        };
        for ocr_line in ["①.@微信", ".@微信"] {
            assert_eq!(
                line_sender(
                    ocr_line,
                    &glued,
                    &strip,
                    &strip,
                    bounds,
                    background,
                    false,
                    || &known,
                    &mut retry
                ),
                "🌻."
            );
        }
        assert_eq!(sender(".@微信", &glued, &strip, false, Some("")), "🌻.");
        // An unknown emoji on a WeChat line: the visual identity, not the guess.
        let none: [emoji_names::Template; 0] = [];
        let mut blind = |_: &RgbImage| None;
        let unknown = line_sender(
            "①.@微信",
            &glued,
            &strip,
            &strip,
            bounds,
            background,
            false,
            || &none,
            &mut blind,
        );
        assert!(
            crate::cursor::fingerprint::is_visual_sender(&unknown),
            "{unknown}"
        );
        // A guess on a line without the WeChat label, or on a cut line, stays unattributed
        // as before: different people's emoji come back as the same guessed symbol.
        let plain = [([2, 10, 40, 34], "☁".to_owned(), 0.6)];
        assert_eq!(sender("☁", &plain, &grey, false, Some("☁")), "");
        assert_eq!(sender("①.@微信", &glued, &strip, true, None), "");
        // A name OCR read is kept as it is; a line it could not read at all is OCR'd
        // again on its own strip before any emoji reading.
        let named = [([2, 10, 106, 34], "学生甲@微信".to_owned(), 0.94)];
        assert_eq!(sender("学生甲@微信", &named, &strip, false, None), "学生甲");
        assert_eq!(sender("", &plain, &grey, false, Some("学生乙")), "学生乙");
    }

    #[test]
    fn aa_039_emoji_nickname_before_the_wechat_label_becomes_the_sender() {
        let background = [243, 246, 251];
        let mut strip = RgbImage::from_pixel(96, 44, Rgb(background));
        image::imageops::overlay(
            &mut strip,
            &image::DynamicImage::ImageRgba8(symbol()).to_rgb8(),
            4,
            4,
        );
        // The overlay above is opaque; repaint the transparent corners.
        for (x, y, p) in symbol().enumerate_pixels() {
            if p[3] == 0 {
                strip.put_pixel(4 + x, 4 + y, Rgb(background));
            }
        }
        let green = Rgb([22, 160, 71]);
        for y in 12..30 {
            for x in 52..90 {
                strip.put_pixel(x, y, green);
            }
        }
        let bounds = [0, 0, 95, 43];
        let rows = [([50, 10, 92, 32], "@微信".to_owned(), 0.99)];
        let known = [emoji_names::Template::new("🌻".into(), symbol(), true).unwrap()];
        assert_eq!(
            emoji_wechat_name("@微信", &rows, &strip, bounds, background, || &known).as_deref(),
            Some("🌻")
        );
        // Without a matching image the internal visual identity is kept.
        assert_eq!(
            emoji_wechat_name("@微信", &rows, &strip, bounds, background, || &[]),
            None
        );
        assert!(
            visual_wechat_name("@微信", &rows, &strip, bounds, background)
                .is_some_and(|v| crate::cursor::fingerprint::is_visual_sender(&v))
        );
        // OCR may guess a symbol for the emoji; a guess is not a read name either.
        let guessed = [
            ([4, 10, 40, 32], "☁".to_owned(), 0.6),
            ([50, 10, 92, 32], "@微信".to_owned(), 0.99),
        ];
        assert_eq!(
            emoji_wechat_name("☁@微信", &guessed, &strip, bounds, background, || {
                &known
            })
            .as_deref(),
            Some("🌻")
        );
        // A name OCR could read is never replaced.
        assert_eq!(
            emoji_wechat_name(
                "可乐导演@微信",
                &rows,
                &strip,
                bounds,
                background,
                || &known
            ),
            None
        );
        // Templates are not even loaded for an ordinary name line.
        let untouched = emoji_wechat_name(
            "可乐导演@微信",
            &rows,
            &strip,
            bounds,
            background,
            || panic!("templates loaded for a readable name"),
        );
        assert_eq!(untouched, None);
    }

    // Local check against real crops and the real WeCom/font images. Crops are
    // named `<code points or none>__<anything>.png`; they must never be committed.
    #[test]
    #[ignore = "needs AA_NICKNAME_CROPS pointing at local crops"]
    fn aa_039_real_nickname_crops() {
        let dir = std::env::var_os("AA_NICKNAME_CROPS").expect("AA_NICKNAME_CROPS");
        let templates = emoji_names::templates();
        println!("templates: {}", templates.len());
        assert!(!templates.is_empty());
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let Some((expect, _)) = name.split_once("__") else {
                continue;
            };
            let im = image::open(&path).unwrap().to_rgb8();
            let (w, h) = (im.width(), im.height());
            let mut edge = std::collections::HashMap::new();
            for x in 0..w {
                for y in [0, h - 1] {
                    *edge.entry(im.get_pixel(x, y).0).or_insert(0) += 1;
                }
            }
            let bg = *edge.iter().max_by_key(|e| e.1).unwrap().0;
            let green = (0..w).find(|&x| {
                (0..h).any(|y| {
                    let p = im.get_pixel(x, y);
                    p[1].saturating_sub(p[0]) > 45 && p[1].saturating_sub(p[2]) > 30
                })
            });
            let got = match green {
                Some(gx) => {
                    let rows = [(
                        [gx as i32, 0, w as i32 - 1, h as i32 - 1],
                        "@微信".to_owned(),
                        0.99,
                    )];
                    let bounds = [0, 0, w as i32 - 1, h as i32 - 1];
                    emoji_wechat_name("@微信", &rows, &im, bounds, bg, || templates)
                }
                None => emoji_names::read(&im, bg, templates),
            };
            let want = (expect != "none").then(|| emoji_names::sequence_text(expect).unwrap());
            println!(
                "{name}: got {got:?}, want {want:?}, closest {:?}",
                emoji_names::closest(&im, bg, templates, green)
            );
            assert_eq!(got, want, "{name}");
            checked += 1;
        }
        assert!(checked > 0);
    }
}
fn flat_photo_gap(im: &RgbImage, bg: [u8; 3], b: Box4, rows: &[Row]) -> bool {
    let [l, t, r, bt] = b;
    if t > bt
        || l > r
        || bt - t > 200
        || rows.iter().any(|v| {
            2 * (t - 2) <= v.0[1] + v.0[3]
                && v.0[1] + v.0[3] <= 2 * (bt + 2)
                && v.0[2] >= l
                && v.0[0] <= r
        })
    {
        return false;
    }
    let mut hist = [[0usize; 256]; 3];
    let mut sums = [0.; 3];
    let mut sq = [0.; 3];
    let n = ((r - l + 1) * (bt - t + 1)) as usize;
    for y in t..=bt {
        for x in l..=r {
            let p = im.get_pixel(x as u32, y as u32);
            for i in 0..3 {
                let v = f64::from(p[i]);
                sums[i] += v;
                sq[i] += v * v;
                hist[i][p[i] as usize] += 1;
            }
        }
    }
    let mut median_dist = 0.0f64;
    for i in 0..3 {
        let mean = sums[i] / n as f64;
        if (sq[i] / n as f64 - mean * mean).max(0.).sqrt() > 2.5 {
            return false;
        }
        let mut count = 0;
        let mut lo = None;
        for (v, &freq) in hist[i].iter().enumerate() {
            count += freq;
            if lo.is_none() && count > (n - 1) / 2 {
                lo = Some(v);
            }
            if count > n / 2 {
                median_dist =
                    median_dist.max((((v + lo.unwrap()) as f64) / 2. - f64::from(bg[i])).abs());
                break;
            }
        }
    }
    median_dist >= 5.0
}
fn combine(
    messages: Vec<ChatMessage>,
    im: &RgbImage,
    layout: &Layout,
    rows: &[Row],
) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    let (x, y) = (layout.chat.left, layout.chat.top);
    for m in messages {
        if let Some(p) = out.last_mut() {
            let (a, b) = (p.bounds, m.bounds);
            if p.kind == "image"
                && m.kind == "image"
                && m.side == p.side
                && (a[0] - b[0]).abs() <= 3
                && (a[2] - b[2]).abs() <= 3
                && b[1] > a[3]
                && flat_photo_gap(
                    im,
                    layout.background,
                    [
                        a[0].max(b[0]) - x,
                        a[3] + 1 - y,
                        a[2].min(b[2]) - x,
                        b[1] - 1 - y,
                    ],
                    rows,
                )
            {
                p.bounds = [a[0], a[1], a[2].max(b[2]), b[3]];
                p.cut |= m.cut;
                p.thumb = Some(sub(im, [a[0] - x, a[1] - y, p.bounds[2] - x, b[3] - y]));
                continue;
            }
        }
        out.push(m);
    }
    out
}

pub(super) fn read(
    im: &RgbImage,
    layout: &Layout,
    ink: &[u8],
    rows: &[Row],
    paper: &BTreeSet<Box4>,
    name_ocr: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> Result<Vec<ChatMessage>> {
    let (w, h) = (im.width() as i32, im.height() as i32);
    let (x0, y0) = (layout.chat.left, layout.chat.top);
    let mut bands: Vec<(i32, i32)> = vec![];
    for (y, row) in ink.chunks_exact(w as usize).enumerate() {
        if !row.iter().any(|&v| v != 0) {
            continue;
        }
        let y = y as i32;
        if let Some(last) = bands.last_mut() {
            if y - last.1 <= 3 {
                last.1 = y;
                continue;
            }
        }
        bands.push((y, y));
    }
    let mut messages = vec![];
    let mut unread_name_lines = vec![];
    let mut skip = None;
    for (index, &(top, bottom)) in bands.iter().enumerate() {
        let height = bottom - top;
        if height < 6 || skip.is_some_and(|j| index <= j) {
            continue;
        }
        if let Some((last, l, r, text)) = glyphs::record(im, layout.background, &bands, index, rows)
        {
            skip = Some(last);
            let end = bands[last].1;
            messages.push(ChatMessage {
                side: if (l as f64) < w as f64 * 0.3 {
                    "left"
                } else {
                    "right"
                },
                sender: String::new(),
                kind: "record",
                text,
                bounds: [l + x0, top + y0, r + x0, end + y0],
                thumb: None,
                fingerprint: String::new(),
                cut: top <= 2 || end >= h - 3,
                sender_cut: false,
                extra: json!({}),
            });
            continue;
        }
        let mut left = w;
        let mut right = 0;
        for y in top..=bottom {
            let row = &ink[(y * w) as usize..((y + 1) * w) as usize];
            if let Some(x) = row.iter().position(|&v| v != 0) {
                left = left.min(x as i32);
                right = right.max(row.iter().rposition(|&v| v != 0).unwrap() as i32);
            }
        }
        let mut tiles = paper.iter().filter(|b| b[1] == top && b[3] == bottom);
        if let Some(b) = tiles.next() {
            if tiles.next().is_none() {
                left = b[0];
                right = b[2];
            }
        }
        let bounds = [left, top, right, bottom];
        let mut inside = glyphs::between(rows, top - 3, bottom + 3);
        inside.sort_by_key(|r| (r.0[1].div_euclid(8), r.0[0]));
        let mut text = glyphs::join(&inside);
        let region = sub(im, bounds);
        let st = region::stats(&region, layout.background);
        let (l, r, wf) = (left as f64, right as f64, w as f64);
        let mut side = if l > wf * 0.3 && r < wf * 0.7
            || ((l + r) / 2. - wf / 2.).abs() <= wf * 0.03
                && l > wf * 0.12
                && r < wf * 0.88
                && st.flat > 0.6
        {
            "center"
        } else if l > wf * 0.3 || r > wf * 0.85 && l > wf * 0.15 {
            "right"
        } else {
            "left"
        };
        let document = if height <= 200 {
            crate::cursor::documents::card(&text)
        } else {
            None
        };
        let blue = i32::from(st.main[2]) - i32::from(st.main[0]) > 30;
        if st.dominant > 0.3 && blue && document.is_none() {
            side = "right";
        }
        let mut m = ChatMessage {
            side,
            kind: "other",
            sender: String::new(),
            text: text.clone(),
            bounds: [left + x0, top + y0, right + x0, bottom + y0],
            thumb: None,
            fingerprint: String::new(),
            cut: top <= 2 || bottom >= h - 3,
            sender_cut: false,
            extra: json!({}),
        };
        // Keep the physical band for bottom measurement and as a sender
        // boundary. A line number is neither an incoming message nor a reply.
        if !m.cut
            && text == "1"
            && !paper.contains(&bounds)
            && empty_panel::matches(im, bounds, &inside)
        {
            m.side = "center";
            m.kind = "empty_code_panel";
            messages.push(m);
            continue;
        }
        let name_score = |rows: &[Row]| {
            rows.iter()
                .filter(|r| !r.1.trim_start().starts_with(['@', '＠']))
                .map(|r| r.2)
                .reduce(f64::min)
                .unwrap_or(0.)
        };
        let mut retries = Vec::new();
        let mut retry = |strip: &RgbImage| {
            let rows = name_ocr(strip)?;
            retries.push((glyphs::name(&glyphs::join(&rows)), name_score(&rows)));
            Some(rows)
        };
        if side == "left" && height <= 30 && !inside.is_empty() && st.name {
            m.kind = "name";
            m.sender = line_sender(
                &text,
                &inside,
                im,
                &region,
                bounds,
                layout.background,
                m.cut,
                emoji_names::templates,
                &mut retry,
            );
        } else if side == "left"
            && height <= 30
            && inside.is_empty()
            && left <= 24.max((wf * 0.08) as i32)
            && st.flat > 0.45
            && st.name
        {
            m.kind = "name";
            m.sender = name_strip(im, bounds, &mut retry);
        } else if paper.contains(&bounds) || height >= 60 && st.dominant < 0.35 && st.flat < 0.5 {
            m.kind = "image";
            m.text.clear();
            m.thumb = Some(region.clone());
        } else if let Some(d) = &document {
            m.kind = "text";
            m.text = format!(
                "{}\n{}",
                d["name"].as_str().unwrap(),
                d["label"].as_str().unwrap()
            );
            m.extra["file"] = d.clone();
        }
        let grey = st.main.iter().max().unwrap() - st.main.iter().min().unwrap() < 20;
        if m.kind == "other"
            && height <= 400
            && st.dominant > 0.3
            && (grey || blue)
            && glyphs::emojis(&region, st.main, &mut inside, left, top)?
        {
            text = glyphs::join(&inside);
            m.text = text.clone();
        }
        if m.kind != "image" && m.kind != "name" && document.is_none() && !text.is_empty() {
            m.kind = "text";
            if let Some(q) = glyphs::quote(&region, st.main, &inside, top) {
                m.text = q["reply"].as_str().unwrap().into();
                m.extra["quote"] = q;
            } else if side == "right"
                && blue
                && !m.cut
                && inside.len() == 1
                && super::ack_dash::reread(im, bounds, &m.text, name_ocr).is_some()
            {
                m.extra["_ack_dash"] = true.into();
            }
        }
        if m.kind == "name" && !m.cut && !m.sender.is_empty() {
            // Use pixels here even when OCR omitted the badge on one of the rows. An
            // unread line keeps its pixel identity unless the nickname matches.
            let end = green_label_start(&region, layout.background).or_else(|| {
                (0..region.width())
                    .find(|&x| (0..region.height()).any(|y| label_green(region.get_pixel(x, y))))
                    .filter(|&x| x >= 3)
            });
            if let Some(signature) =
                super::sender_labels::signature(&region, layout.background, end)
            {
                let score = retries
                    .iter()
                    .filter(|(name, _)| name == &m.sender)
                    .map(|(_, score)| *score)
                    .reduce(f64::max)
                    .unwrap_or_else(|| name_score(&inside));
                m.extra["_label"] = json!([top, score, signature]);
            }
        }
        if m.kind == "name" && m.sender.is_empty() && !m.cut {
            unread_name_lines.push(bounds);
        }
        messages.push(m);
    }
    let mut sender = String::new();
    let mut sender_cut = false;
    let mut alias = None;
    let mut label = None;
    let mut result = vec![];
    for mut m in combine(messages, im, layout, rows) {
        if m.kind == "name" {
            label = m.extra.get("_label").cloned();
            sender = m.sender;
            sender_cut = m.cut;
            let ocr = glyphs::name(&m.text);
            alias = (!m.cut && crate::cursor::reader_roles::is_emoji_alias(&ocr, &sender)).then_some(ocr);
            continue;
        }
        if m.side == "left" {
            m.sender = sender.clone();
            m.sender_cut = sender_cut;
            if let Some(label) = &label {
                m.extra["_label"] = label.clone();
            }
            if let Some(ocr) = &alias { m.extra["sender_alias"] = json!(ocr); }
        } else if m.side == "center" || crate::cursor::fingerprint::is_visual_sender(&sender) {
            sender.clear();
            alias = None;
            label = None;
            sender_cut = false;
        }
        if let Some(thumb) = &m.thumb {
            m.fingerprint = dhash(thumb, 16);
        } else {
            m.fingerprint = text_key(&m.text);
            if let Some(text) = m.extra["quote"]["text"].as_str() {
                m.fingerprint.push('|');
                m.fingerprint.extend(text_key(text).chars().take(20));
            }
        }
        if !m.fingerprint.is_empty() {
            result.push(m);
        }
    }
    blank_names::assign(im, layout, rows, &unread_name_lines, &mut result, name_ocr);
    Ok(result)
}
