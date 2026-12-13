//! A full-frame OCR pass can read an em dash in a short outgoing
//! acknowledgement as 一. Never apply a substitution to student names.
use super::{Box4, Row};
use image::{
    RgbImage,
    imageops::{FilterType, crop_imm, resize},
};

// Require a complete single line of full-width Han characters. An em dash
// spans more than one character cell. Check the original pixels, including
// the empty area above and below, before spending time on another OCR pass.
fn long_stroke(image: &RgbImage, [l, t, r, b]: Box4, index: i32, cells: i32) -> bool {
    let dark = |x: i32, y: i32| {
        image
            .get_pixel(x as u32, y as u32)
            .0
            .iter()
            .all(|&v| v < 150)
    };
    let (mut x0, mut x1, mut y0, mut y1) = (r, l, b, t);
    for y in t..=b {
        for x in l..=r {
            if dark(x, y) {
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
    }
    let w = x1 - x0 + 1;
    let h = y1 - y0 + 1;
    if !(12..=44).contains(&h) || w * 4 < h * cells * 3 || w * 4 > h * cells * 5 {
        return false;
    }
    let pitch = w / cells;
    let expected = x0 + index * w / cells;
    for y in y0 + h * 2 / 5..=y0 + h * 3 / 5 {
        let mid = expected + pitch / 2;
        if !dark(mid, y) {
            continue;
        }
        let mut start = mid;
        let mut end = mid;
        while start > x0 && dark(start - 1, y) {
            start -= 1;
        }
        while end < x1 && dark(end + 1, y) {
            end += 1;
        }
        let length = end - start + 1;
        if (start - expected).abs() * 4 > pitch
            || length * cells <= w
            || length * 4 > pitch * 5
            || length <= h
        {
            continue;
        }
        if (y0..=y1).all(|j| (j - y).abs() <= 1 || (start..=end).all(|x| !dark(x, j))) {
            return true;
        }
    }
    false
}

pub(super) fn reread(
    image: &RgbImage,
    bounds: Box4,
    text: &str,
    read: &mut dyn FnMut(&RgbImage) -> Option<Vec<Row>>,
) -> Option<String> {
    let (left, right) = crate::cursor::ack_claim::split_name(text, '一')?;
    let name_cells = left.chars().count() + 1 + right.chars().count();
    let [l, t, r, b] = bounds;
    let (w, h) = (r - l + 1, b - t + 1);
    let pad = (h / 7).max(3);
    if !(25..=96).contains(&h)
        || !(80..=850).contains(&w)
        || l < pad
        || t < pad
        || r + pad >= image.width() as i32
        || b + pad >= image.height() as i32
        || !long_stroke(
            image,
            bounds,
            left.chars().count() as i32 + 1,
            name_cells as i32 + 3,
        )
    {
        return None;
    }
    let crop = crop_imm(
        image,
        (l - pad) as u32,
        (t - pad) as u32,
        (w + 2 * pad) as u32,
        (h + 2 * pad) as u32,
    )
    .to_image();
    let read_line = |mut rows: Vec<Row>| -> Option<String> {
        if rows.is_empty() || rows.iter().any(|row| row.2 < 0.7) {
            return None;
        }
        rows.sort_by_key(|row| row.0[0]);
        let top = rows.iter().map(|row| row.0[1]).max()?;
        let bottom = rows.iter().map(|row| row.0[3]).min()?;
        if bottom <= top {
            return None;
        }
        let line = rows.iter().map(|row| row.1.as_str()).collect::<String>();
        Some(
            line.strip_prefix(['@', '＠'])?
                .strip_suffix("收到")?
                .trim_end()
                .to_owned(),
        )
    };
    let expected = format!("{left}—{right}");
    let first = read_line(read(&crop)?)?;
    if first != expected && first != format!("{left}-{right}") {
        return None;
    }
    let big = resize(
        &crop,
        2 * crop.width(),
        2 * crop.height(),
        FilterType::CatmullRom,
    );
    // Only the enlarged read may resolve the precise character. A
    // hyphen or a missing character on its own is inconclusive.
    (read_line(read(&big)?)? == expected).then(|| text.replacen('一', "—", 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    const OBSERVED: &str = "＠甲乙丙丁一小同学 收到";
    const BOUNDS: Box4 = [22, 20, 231, 61];
    const INK: Rgb<u8> = Rgb([33, 33, 33]);

    fn bubble(stroke: u32) -> RgbImage {
        let mut image = RgbImage::from_pixel(260, 90, Rgb([245, 247, 250]));
        for x in 22..=231 {
            for y in 20..=61 {
                image.put_pixel(x, y, Rgb([190, 220, 253]));
            }
        }
        for i in 0..11 {
            let start = 35 + 16 * i + if i > 5 { 2 } else { 0 } + if i >= 9 { 6 } else { 0 };
            if i == 5 {
                for x in start..start + stroke {
                    image.put_pixel(x, 42, INK);
                }
            } else {
                for x in start..start + 14 {
                    for y in 33..49 {
                        image.put_pixel(x, y, INK);
                    }
                }
            }
        }
        image
    }

    fn rows(stroke: char) -> Vec<Row> {
        vec![
            ([162, 3, 195, 20], "收到".into(), 0.93),
            ([15, 4, 92, 18], "@甲乙丙丁".into(), 0.99),
            ([95, 4, 154, 19], format!("{stroke}小同学"), 0.96),
        ]
    }

    #[test]
    fn fs_delivery_051_confirm_a_dash_from_pixels_and_two_aligned_rereads_only() {
        let image = bubble(17);
        let mut sizes = vec![];
        let got = reread(&image, BOUNDS, OBSERVED, &mut |crop| {
            sizes.push(crop.dimensions());
            Some(rows(if crop.width() == 222 { '-' } else { '—' }))
        });
        assert_eq!(sizes, [(222, 54), (444, 108)]);
        assert_eq!(got.as_deref(), Some("＠甲乙丙丁—小同学 收到"));

        let mut contaminated = image.clone();
        contaminated.put_pixel(120, 36, INK);
        let mut unexpected = |_: &RgbImage| -> Option<Vec<Row>> { panic!("unexpected OCR") };
        for im in [&bubble(15), &contaminated] {
            assert_eq!(reread(im, BOUNDS, OBSERVED, &mut unexpected), None);
        }
        for text in [
            "＠甲一乙 收到",
            "＠甲乙一一小同学 收到",
            "甲乙丙丁一小同学收到",
            "＠甲乙丙丁一小同学 收到啦",
            "＠甲乙丙丁-小同学 收到",
            "＠甲乙丙丁一小A学 收到",
        ] {
            assert_eq!(reread(&image, BOUNDS, text, &mut unexpected), None);
        }
        for bounds in [[0, 20, 231, 61], [22, 20, 265, 61], [22, 20, 231, 100]] {
            assert_eq!(reread(&image, bounds, OBSERVED, &mut unexpected), None);
        }
        assert_eq!(reread(&image, BOUNDS, OBSERVED, &mut |_| None), None);
        for index in 0..6 {
            let mut ambiguous = rows('—');
            match index {
                0 => ambiguous[0].2 = 0.42,
                1 => ambiguous[0].0 = [162, 22, 195, 35],
                2 => ambiguous[1].1 = "@甲乙丁丙".into(),
                3 => ambiguous[0].1 = "收".into(),
                4 => ambiguous = rows('-'),
                _ => ambiguous = rows('一'),
            }
            for first in [false, true] {
                let mut count = 0;
                let got = reread(&image, BOUNDS, OBSERVED, &mut |_| {
                    count += 1;
                    Some(if (count == 1) == first {
                        ambiguous.clone()
                    } else {
                        rows('—')
                    })
                });
                // Only the first read may use a hyphen.
                assert_eq!(got.is_some(), first && index == 4);
            }
        }
    }
}
