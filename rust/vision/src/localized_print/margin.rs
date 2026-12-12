use super::Recheck;
use crate::reading_ink;
use image::RgbImage;
use std::collections::BTreeSet;

impl Recheck {
    /// A short stroke across the answer margin can point to a question even if
    /// the rest of the ink runs off the photo. Never infer a grade or a letter.
    pub fn marked_reading_margins(&self) -> BTreeSet<u32> {
        let stems = reading_ink::locations(&self.rows, self.image.width(), &(1..100).collect());
        stems
            .iter()
            .filter_map(|(&n, &[left, top, _, end])| {
                let h = end - top;
                let adjacent = [n - 1, n + 1].iter().any(|other| {
                    stems
                        .get(other)
                        .is_some_and(|b| (b[0] - left).abs() <= h && (b[1] - top) * (other - n) > h)
                });
                (adjacent && crosses_margin(&self.image, left, top, h)).then_some(n as u32)
            })
            .collect()
    }
}

fn crosses_margin(image: &RgbImage, x: i32, y: i32, h: i32) -> bool {
    if h < 8
        || x < 2 * h
        || x + h > image.width() as i32
        || y < 0
        || y + 2 * h > image.height() as i32
    {
        return false;
    }
    // Only inspect the local paper, not the desk or frame that can dominate
    // whole-page ink detection. The stroke must reach the printed number.
    let mut columns = 0;
    let mut near_number = 0;
    let mut pixels = 0;
    let mut last: Option<(i32, i32)> = None;
    let qualifies =
        |cols: i32, near: i32, ink: i32| cols >= 2 * h && near * 4 >= h && ink * 4 <= cols * h;
    for col in x - 2 * h..x + h / 2 {
        let mut red = 0;
        let mut sum = 0;
        for row in y..y + h + h / 2 {
            let [r, g, b] = image[(col as u32, row as u32)].0.map(i16::from);
            if r >= 75 && r - g >= 18 && r - b >= 10 && b + 4 >= g {
                red += 1;
                sum += row - y;
            }
        }
        if red > 0 {
            // Allow tiny breaks in faint ink, but never pool separate strokes.
            let center = sum / red;
            if last.is_some_and(|(c, r)| col - c > 1 + h / 10 || (center - r).abs() > h / 5) {
                if qualifies(columns, near_number, pixels) {
                    return true;
                }
                columns = 0;
                near_number = 0;
                pixels = 0;
            }
            last = Some((col, center));
            columns += 1;
            near_number += i32::from(col >= x);
            pixels += red;
        }
    }
    qualifies(columns, near_number, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn fs_vision_040_only_a_stroke_reaching_the_printed_row_counts() {
        let mut page = Recheck {
            image: RgbImage::from_pixel(500, 400, Rgb([174, 171, 166])),
            rows: (0..3)
                .map(|i| {
                    (
                        [80, 50 + i * 100, 440, 80 + i * 100],
                        format!("{}. Why did the visitor return?", i + 11),
                        0.97,
                    )
                })
                .collect(),
        };
        let stroke = |page: &mut Recheck, end, color, thickness| {
            for x in 0..end {
                for y in 0..thickness {
                    page.image.put_pixel(x, 180 + x / 12 + y, Rgb(color));
                }
            }
        };
        for (end, color, thickness) in [
            (60, [135, 100, 107], 3),
            (95, [45, 45, 45], 4),
            (95, [165, 123, 85], 3),
            (95, [135, 100, 107], 24),
        ] {
            let mut other = Recheck {
                image: page.image.clone(),
                rows: page.rows.clone(),
            };
            stroke(&mut other, end, color, thickness);
            assert!(other.marked_reading_margins().is_empty());
        }
        stroke(&mut page, 95, [135, 100, 107], 3);
        assert_eq!(page.marked_reading_margins(), BTreeSet::from([12]));
        let mut split = Recheck {
            image: page.image.clone(),
            rows: page.rows.clone(),
        };
        for x in 58..68 {
            for y in 180..192 {
                split.image.put_pixel(x, y, Rgb([174, 171, 166]));
            }
        }
        assert!(split.marked_reading_margins().is_empty());
        page.image.put_pixel(94, 152, Rgb([135, 100, 107]));
        assert_eq!(page.marked_reading_margins(), BTreeSet::from([12]));
        page.rows = vec![page.rows[1].clone()];
        assert!(page.marked_reading_margins().is_empty());
    }
}
