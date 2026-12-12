//! A blank, right-aligned code panel still paints a line number in its gutter.
//! Require the complete border and an entirely empty body. The supported
//! palette is deliberately narrow: any doubt leaves ordinary OCR untouched.
use super::{Box4, ChatMessage, RgbImage, Row};

impl ChatMessage {
    pub(crate) fn empty_code_panel(&self) -> bool {
        self.side == "center" && self.kind == "empty_code_panel"
    }
}

pub(super) fn matches(im: &RgbImage, [l, t, r, b]: Box4, rows: &[Row]) -> bool {
    const WHITE: [u8; 3] = [255; 3];
    const EDGE: [u8; 3] = [228, 231, 235];
    const GUTTER: [u8; 3] = [243, 243, 244];
    let [([x0, y0, x1, y1], token, _)] = rows else {
        return false;
    };
    let w = im.width() as i32;
    if token.trim() != "1"
        || !(24..=48).contains(&(b - t))
        || l < w / 12
        || l > w / 4
        || w - r > w / 24
        || r - l < 400
    {
        return false;
    }
    let pixels = im.as_raw().as_chunks::<3>().0;
    let line = |y: i32| {
        let start = y as usize * w as usize + l as usize;
        &pixels[start..=start + (r - l) as usize]
    };
    let mid = line((t + b) / 2);
    let Some(start) = mid.iter().position(|&p| p == WHITE) else {
        return false;
    };
    let end = mid.iter().rposition(|&p| p == WHITE).unwrap() + 1;
    if !(30..=54).contains(&start)
        || !(1..=3).contains(&(mid.len() - end))
        || *x0 < l
        || *x1 >= l + start as i32
        || *x0 >= *x1
        || *y0 >= *y1
    {
        return false;
    }
    // The ink mask can omit one rounded edge. Find the actual border on
    // both sides of the band before checking every pixel of the white area.
    let edge = |y: i32| line(y)[12..end - 12].iter().all(|&p| p == EDGE);
    // Accept one continuous outline, never two separated rules with a
    // possible line of content between them.
    let border = |first, last| {
        let mut hits = (first..=last).filter(|&y| edge(y));
        let start = hits.next()?;
        let end = hits.next().unwrap_or(start);
        (end - start <= 1 && hits.next().is_none()).then_some((start, end))
    };
    let top = border((t - 6).max(0), t + 5);
    let bottom = border(b - 5, (b + 6).min(im.height() as i32 - 1));
    let (Some((outer_top, top)), Some((bottom, outer_bottom))) = (top, bottom) else {
        return false;
    };
    let height = bottom - top - 1;
    if outer_top == 0
        || outer_bottom == im.height() as i32 - 1
        || !(24..=46).contains(&height)
        || !(1..=12).contains(&(start as i32 - height))
        || *y0 <= top
        || *y1 >= bottom
    {
        return false;
    }
    let mut ink = 0;
    for y in top + 1..bottom {
        let row = line(y);
        if !row[start..end].iter().all(|&p| p == WHITE) {
            return false;
        }
        // Rounded corners differ by one row between scroll positions.
        let inset = (y - top).min(bottom - y);
        if inset >= 8 && row[0] != EDGE || inset >= 5 && row[end] != EDGE {
            return false;
        }
        for (x, &p) in row[1..start].iter().enumerate() {
            if p != GUTTER {
                let column = l + 1 + x as i32;
                if x < start / 4
                    || x >= start * 4 / 5
                    || inset < 4
                    || column < *x0 - 1
                    || column > *x1 + 1
                    || y < *y0 - 1
                    || y > *y1 + 1
                {
                    return false;
                }
                ink += usize::from(p.iter().all(|&v| v < 160));
            }
        }
    }
    (8..=100).contains(&ink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::{
        chat::{Layout, parse_rows},
        controls::Rect,
    };
    use image::Rgb;

    const BG: [u8; 3] = [245, 247, 250];
    const BOX: Box4 = [100, 36, 783, 70];

    fn frame() -> (RgbImage, Row) {
        let mut image = RgbImage::from_pixel(800, 160, Rgb(BG));
        for y in 36..=70 {
            for x in 100..=783 {
                let color = if y == 36 || y == 70 || x == 100 || x >= 782 {
                    [228, 231, 235]
                } else if (45..=56).contains(&y) && (119..=121).contains(&x) {
                    [32; 3]
                } else if x < 139 {
                    [243, 243, 244]
                } else {
                    [255; 3]
                };
                image.put_pixel(x, y, Rgb(color));
            }
        }
        (image, ([114, 42, 126, 60], "1".into(), 0.95))
    }

    fn parse(im: &RgbImage, rows: &[Row]) -> Vec<ChatMessage> {
        let layout = Layout {
            background: BG,
            chat: Rect {
                left: 50,
                top: 60,
                right: 850,
                bottom: 220,
            },
            header: Rect::default(),
            sidebar: Rect::default(),
            composer: Rect::default(),
        };
        parse_rows(im, &layout, rows, &mut |_| None, None, 0)
            .unwrap()
            .messages
    }

    #[test]
    fn fs_read_081_only_a_fully_empty_gutter_is_layout() {
        let (im, row) = frame();
        let one = std::slice::from_ref(&row);
        let chat = parse(&im, one);
        assert_eq!(chat.len(), 1);
        assert!(chat[0].empty_code_panel());
        assert_eq!(chat[0].bounds, [150, 96, 833, 130]);
        assert!(chat[0].sender.is_empty());
        assert_eq!(chat[0].fingerprint, "1");
        assert!(matches(&im, [100, 40, 783, 70], one));
        assert!(matches(&im, [100, 36, 783, 66], one));
        // Fail closed on possible text, palette changes, crop and damaged borders.
        for (x, y) in [
            (139, 37),
            (222, 40),
            (650, 53),
            (781, 69),
            (610, 36),
            (670, 70),
            (100, 52),
            (100, 45),
            (782, 54),
            (782, 41),
            (102, 48),
        ] {
            let mut other = im.clone();
            other.put_pixel(x, y, Rgb([240; 3]));
            assert!(!matches(&other, BOX, one), "{x} {y}");
            assert!(!parse(&other, one).iter().any(ChatMessage::empty_code_panel));
        }
        assert!(!matches(&im, [100, 43, 783, 70], one));
        // A second rule must not hide ink between it and the real edge.
        for (edge, dot) in [(40, 38), (66, 68)] {
            let mut extra = im.clone();
            for x in 112..770 {
                extra.put_pixel(x, edge, Rgb([228, 231, 235]));
            }
            extra.put_pixel(500, dot, Rgb([0; 3]));
            assert!(!matches(&extra, BOX, one));
        }
        let mut thick = im.clone();
        for x in 100..=783 {
            for y in [35, 71] {
                thick.put_pixel(x, y, Rgb([228, 231, 235]));
            }
        }
        assert!(matches(&thick, [100, 35, 783, 71], one));
        let mut two = im.clone();
        for y in 45..=56 {
            for x in 128..=130 {
                two.put_pixel(x, y, Rgb([32; 3]));
            }
        }
        assert!(!matches(&two, BOX, one));
        assert!(!matches(
            &im,
            BOX,
            &[([142, 40, 156, 60], "1".into(), 0.94)]
        ));
        assert!(!matches(&im, BOX, &[(row.0, "2".into(), 0.94)]));
        assert!(!matches(
            &im,
            BOX,
            &[row.clone(), ([201, 42, 250, 60], "题".into(), 0.2)]
        ));
        let mut normal = RgbImage::from_pixel(800, 160, Rgb(BG));
        for y in 36..=70 {
            for x in 22..=82 {
                normal.put_pixel(x, y, Rgb([220; 3]));
            }
        }
        let real = parse(&normal, &[([33, 42, 46, 60], "1".into(), 0.97)]);
        assert_eq!(real.len(), 1);
        assert_eq!(
            (real[0].side, real[0].kind, real[0].text.as_str()),
            ("left", "text", "1")
        );
    }
}
