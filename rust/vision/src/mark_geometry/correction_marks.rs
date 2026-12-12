//! A descending line cut by a black handwritten choice can become two small
//! components. The separate mark below the line distinguishes it from a tick.
//! This is evidence of a question to discuss, never of the answer or its grade.
use super::*;

fn descending(mask: &GrayImage, [x, y, r, b]: BoxRect) -> bool {
    let mut n = 0.;
    let (mut sx, mut sy, mut xx, mut yy, mut xy) = (0., 0., 0., 0., 0.);
    for j in y..b {
        for i in x..r {
            if mask[(i as u32, j as u32)][0] == 0 {
                continue;
            }
            let (a, c) = (f64::from(i - x), f64::from(j - y));
            n += 1.;
            sx += a;
            sy += c;
            xx += a * a;
            yy += c * c;
            xy += a * c;
        }
    }
    let (xx, yy, xy) = (n * xx - sx * sx, n * yy - sy * sy, n * xy - sx * sy);
    n >= 12.
        && xx > 0.
        && yy > 0.
        && xy > 0.
        && xy * xy >= 0.39 * xx * yy
        && xy > xx * 0.4
        && xy < 2.8 * xx
}

fn dark_choice(image: &RgbImage, a: BoxRect, b: BoxRect, h: i32) -> bool {
    let (mx, my) = ((a[2] + b[0]) / 2, (a[3] + b[1]) / 2);
    let radius = (h / 8).max(2);
    let mut dark = 0;
    for y in my - radius..=my + radius {
        for x in mx - radius..=mx + radius {
            if let Some(c) = image.get_pixel_checked(x as u32, y as u32)
                && c.0.into_iter().max().unwrap_or(255) < 110
            {
                dark += 1;
            }
        }
    }
    dark >= radius * radius / 2
}

fn crossed(
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    stem: BoxRect,
    limit: i32,
) -> bool {
    let [x, top, _, end] = stem;
    let h = end - top;
    if h < 12 {
        return false;
    }
    let near: Vec<_> = boxes
        .iter()
        .copied()
        .filter(|&[l, t, r, b]| {
            l >= 0
                && t >= 0
                && r <= image.width() as i32
                && b <= image.height() as i32
                && l >= x - h * 3 / 2
                && r <= x + h * 3 / 2
                && t >= top + h / 4
                && t < limit
                && r - l >= h / 4
                && b - t >= h / 4
                && r - l <= 2 * h
                && b - t <= 2 * h
        })
        .collect();
    for &a in &near {
        if a[1] > end + h / 3 || a[0] > x + h / 4 || a[2] < x - h / 3 || !descending(mask, a) {
            continue;
        }
        for &b in &near {
            let dx = b[0] - a[2];
            let dy = b[1] - a[3];
            let w = b[2] - a[0];
            let d = b[3] - a[1];
            if dx < -h / 5
                || dx > h / 2
                || dy < -h / 5
                || dy > h / 2
                || w < h * 3 / 4
                || w > h * 2
                || d < h * 3 / 4
                || d > h * 2
                || d * 2 < w
                || d * 2 > 3 * w
                || !descending(mask, b)
                || !dark_choice(image, a, b, h)
            {
                continue;
            }
            if near.iter().any(|&[l, t, r, u]| {
                t >= b[3] - h / 6
                    && t <= b[3] + h * 2 / 3
                    && u - t >= h / 2
                    && r - l >= h / 3
                    && (l - a[0]).abs() < h / 2
                    && r <= b[2] + h / 4
            }) {
                return true;
            }
        }
    }
    false
}
pub(super) fn apply(
    v: &mut Value,
    image: &RgbImage,
    mask: &GrayImage,
    boxes: &[BoxRect],
    readings: &[Row],
) {
    if boxes.len() < 3 || image.dimensions() != mask.dimensions() {
        return;
    }
    let unique = unique_rows(&reading_rows(v));
    let anchors = locations(readings, image.width(), &unique.keys().copied().collect());
    for (&n, stem) in &anchors {
        // An inferred dropped tens digit can alias a real single-digit question.
        if anchors.iter().any(|(other, b)| *other != n && b == stem) {
            continue;
        }
        let Some(&pos) = unique.get(&n) else { continue };
        let item = at(v, pos);
        let material = &v["materials"][pos.0];
        if material["type"] != "阅读理解"
            || material["verified_wrong"].is_array()
            || truthy(&item["verified"])
            || !matches!(text(&item["mark"]), "对" | "未批改" | "看不清")
        {
            continue;
        }
        let h = stem[3] - stem[1];
        let limit = anchors
            .values()
            .filter(|b| b[1] > stem[1] && (b[0] - stem[0]).abs() <= h)
            .map(|b| b[1])
            .min()
            .unwrap_or(image.height() as i32);
        if crossed(image, mask, boxes, *stem, limit) {
            at_mut(v, pos)["margin_correction"] = true.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgb};

    #[test]
    fn fs_vision_046_split_slash_requires_dark_choice_and_separate_correction() {
        let stem = [55, 20, 380, 70];
        let rows = vec![(stem, "17. Why did the visitor leave?".to_owned(), 0.98)];
        let mut image = RgbImage::from_pixel(400, 240, Rgb([233; 3]));
        let mut mask = GrayImage::new(400, 240);
        let boxes = [[31, 57, 63, 88], [67, 93, 98, 125], [32, 127, 64, 168]];
        for (i, &[l, t, r, b]) in boxes.iter().enumerate() {
            for col in l + 3..r - 3 {
                let row = if i == 2 { b - col + l } else { t + col - l };
                for v in row..row + 3 {
                    mask.put_pixel(col as u32, v as u32, Luma([1]));
                }
            }
        }
        let test = |image: &RgbImage, ink: &GrayImage, marks: &[BoxRect], grade: &str| {
            let mut v = json!({"materials":[{"type":"阅读理解","items":[{"number":"17","mark":grade,"student":"A"}]}]});
            apply(&mut v, image, ink, marks, &rows);
            let item = &v["materials"][0]["items"][0];
            assert_eq!(item["mark"], grade);
            assert_eq!(item["student"], "A");
            item["margin_correction"] == true
        };
        assert!(!test(&image, &mask, &boxes, "对"));
        for x in 59..71 {
            for y in 85..96 {
                image.put_pixel(x, y, Rgb([30; 3]));
            }
        }
        for grade in ["对", "看不清", "未批改"] {
            assert!(test(&image, &mask, &boxes, grade));
        }
        let mut repeated = json!({"materials":[{"type":"阅读理解","items":[
            {"number":7,"mark":"对"},{"number":16,"mark":"对"},
            {"number":17,"mark":"对"},{"number":18,"mark":"对"}]}]});
        let stems = vec![
            ([55, 1, 320, 18], "16. What was the weather?".into(), 0.98),
            (stem, "7. Why did the visitor leave?".into(), 0.98),
            ([55, 187, 376, 209], "18. Who was on the bus?".into(), 0.98),
        ];
        let aliased = locations(&stems, 400, &[7, 16, 17, 18].into_iter().collect());
        assert_eq!(aliased[&7], aliased[&17]);
        apply(&mut repeated, &image, &mask, &boxes, &stems);
        assert!(!repeated.to_string().contains("margin_correction"));
        assert!(!test(&image, &mask, &boxes[..2], "对"));
        let mut other = boxes;
        other[2] = [210, 127, 258, 176];
        assert!(!test(&image, &mask, &other, "对"));
        for x in 67..98 {
            for y in 93..125 {
                mask.put_pixel(x, y, Luma([u8::from(y == 124 - (x - 67))]));
            }
        }
        assert!(!test(&image, &mask, &boxes, "对"));
    }
}
