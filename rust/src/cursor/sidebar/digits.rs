//! A single white digit on a red sidebar badge is often only 6–12 pixels
//! high. A faint top bar can disappear when the text detector resizes a 7.

struct Stroke {
    end: usize,
    centre: usize,
    width: usize,
}

// The caller has already removed bright pixels connected to the border.
// Measure row centres in half-pixels to keep weak anti-aliased strokes.
pub(super) fn stroke(ink: &[f32], w: usize) -> Option<u32> {
    let h = ink.len() / w;
    if 10 * w.max(h) > 11 * w.min(h) || !ink.iter().any(|&v| v >= 0.5) {
        return None;
    }
    let mut shape = Vec::with_capacity(h);
    let (mut left, mut right, mut top) = (w, 0, h);
    let mut solid = true;
    for (y, row) in ink.chunks_exact(w).enumerate() {
        let white = |&v: &f32| v > 0.15;
        let Some(x) = row.iter().position(white) else {
            continue;
        };
        let end = row.iter().rposition(white)?;
        top = top.min(y);
        if y != top + shape.len() {
            return None;
        }
        left = left.min(x);
        right = right.max(end);
        solid &= row[x..=end].iter().all(white);
        shape.push(Stroke {
            end,
            centre: x + end,
            width: end + 1 - x,
        });
    }
    let rows = shape.len();
    if rows < 6
        || left == 0
        || right + 1 >= w
        || top == 0
        || top + rows >= h
        || (top * 2 + rows).abs_diff(h) > 4
        || (left + right + 1).abs_diff(w) > 4
    {
        return None;
    }
    let cols = right + 1 - left;
    let mid = left + right;
    let stem = rows.div_ceil(3);
    let body = &shape[stem..];
    let last = shape[rows - 1].centre;

    // A 7 has a flat cap and a single sloping stroke from right to left.
    if solid
        && cols >= 4
        && 10 * cols <= 9 * rows
        && shape[..2].iter().any(|s| 5 * s.width >= 4 * cols)
        && body.iter().all(|s| s.width <= 3.max(rows / 4))
        && shape[2].centre >= mid
        && last <= mid
        && shape[2].centre > shape[rows - 2].centre
        && 2 * (shape[2].centre - last) >= cols
        && shape[2..]
            .windows(2)
            .all(|p| p[1].centre <= p[0].centre + 1 && p[0].centre <= p[1].centre + 3)
    {
        return Some(7);
    }

    // A 1 may have a short left hook and a bottom serif. Require a
    // straight, narrow stem. A detached dot or extra stroke is ambiguous.
    let (shaft, foot) = body.split_at(body.len() - if rows >= 8 { 2 } else { 1 });
    let centre = shaft.iter().map(|r| r.centre).min()?;
    (3 * cols <= 2 * rows
        && centre + 1 >= mid
        && shape[..stem]
            .iter()
            .all(|s| s.centre <= centre + 1 && centre <= s.centre + 4 && 2 * s.end <= centre + 2)
        && shaft
            .iter()
            .all(|s| s.centre <= centre + 1 && s.width <= 2.max(rows / 5))
        && foot.iter().all(|s| s.centre.abs_diff(centre) <= 1))
    .then_some(1)
}

pub(super) fn recognized(text: &str, w: i32, h: i32) -> Option<u32> {
    if !text.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = text
        .trim()
        .replace(['O', 'o'], "0")
        .replace(['l', 'I'], "1");
    if digits == "99+" {
        return Some(99);
    }
    // Do not accept part of a label or one remaining digit of a wide badge.
    if digits.starts_with('0') || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<u32>()
        .ok()
        .filter(|&n| n >= 10 || w * 10 <= h * 11)
}

#[cfg(test)]
mod tests {
    use super::super::read_badge;
    use image::{Rgb, RgbImage};

    fn badge(width: u32, background: [u8; 3]) -> RgbImage {
        RgbImage::from_fn(width, 16, |x, y| {
            let dx = 15_i32 - (2 * x.min(width - 1 - x)) as i32;
            let dy = 15_i32 - 2 * y as i32;
            if dx * dx + dy * dy <= 256 {
                Rgb([240, 50, 50])
            } else {
                Rgb(background)
            }
        })
    }

    #[test]
    fn fs_read_148_dim_seven_and_vertical_one_before_ocr() {
        for background in [[255; 3], [42, 126, 235]] {
            for end in [6, 7] {
                let mut seven = badge(16, background);
                // Below the previous 0.5 mask threshold. Without the cap
                // the diagonal alone can look like a narrow upright 1.
                for x in 5..=10 {
                    seven.put_pixel(x, 3, Rgb([255, 160, 160]));
                }
                for (i, x) in [10, 10, 9, 9, 8, 8, 7, end].into_iter().enumerate() {
                    seven.put_pixel(x, i as u32 + 4, Rgb([255; 3]));
                }
                assert_eq!(
                    read_badge(&seven, |_| panic!("clear seven")).unwrap(),
                    Some(7)
                );
            }
            let mut one = badge(16, background);
            for y in 3..13 {
                one.put_pixel(8, y, Rgb([255; 3]));
            }
            assert_eq!(
                read_badge(&one, |_| panic!("straight one")).unwrap(),
                Some(1)
            );
            for (x, y) in [(7, 4), (6, 5), (7, 12), (9, 12)] {
                one.put_pixel(x, y, Rgb([255; 3]));
            }
            assert_eq!(read_badge(&one, |_| panic!("hooked one")).unwrap(), Some(1));
        }
    }

    #[test]
    fn fs_read_149_wide_badges_and_unreadable_counts() {
        let mut wide = badge(24, [255; 3]);
        assert_eq!(read_badge(&wide, |_| panic!("no digits")).unwrap(), None);
        for y in 4..12 {
            wide.put_pixel(12, y, Rgb([255; 3]));
        }
        for s in ["1", "7", "+", "X7", "12X3", "O", "II", "IO", "", "1000"] {
            assert_eq!(read_badge(&wide, |_| Ok(s.into())).unwrap(), None, "{s}");
        }
        for (s, n) in [
            ("11", 11),
            ("I7", 17),
            ("71", 71),
            ("77", 77),
            ("9O", 90),
            ("99+", 99),
        ] {
            assert_eq!(read_badge(&wide, |_| Ok(s.into())).unwrap(), Some(n), "{s}");
        }
        let mut two = badge(16, [255; 3]);
        for y in 4..12 {
            for x in [6, 9] {
                two.put_pixel(x, y, Rgb([255; 3]));
            }
        }
        assert_eq!(read_badge(&two, |_| Ok("11".into())).unwrap(), Some(11));
        assert_eq!(read_badge(&two, |_| Ok("".into())).unwrap(), None);
    }
    #[test]
    fn fs_read_151_faint_noise_does_not_add_a_diagonal_or_extra_digit() {
        let mut ink = [0.; 256];
        ink[4 * 16 + 6..4 * 16 + 10].fill(1.);
        for y in 5..12 {
            ink[y * 16 + 8] = 1.;
        }
        ink[11 * 16 + 6..11 * 16 + 8].fill(20. / 130.);
        assert_ne!(super::stroke(&ink, 16), Some(7));
        for p in &mut ink {
            *p *= 0.3;
        }
        assert_eq!(super::stroke(&ink, 16), None);
        for raw in ["7", "I", "IO", "II", "X9", "0"] {
            assert_eq!(super::recognized(raw, 20, 16), None);
        }
        assert_eq!(super::recognized("17", 20, 16), Some(17));
    }
}
