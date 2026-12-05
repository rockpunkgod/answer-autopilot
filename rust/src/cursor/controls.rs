//! Pixel and OCR geometry used to verify the target conversation and inspect the send button.
use super::{
    fingerprint::{norm_name, read_name},
    pixels::Pixels,
};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
#[derive(Copy, Clone, Debug)]
pub struct Layout {
    pub chat: Rect,
    pub header: Rect,
    pub sidebar: Rect,
    pub composer: Rect,
    pub background: [u8; 3],
}
pub type Point = (f64, f64);
#[derive(Copy, Clone, Debug, Default)]
pub struct Composer {
    pub send: Option<Point>,
    pub enabled: bool,
    pub blank: bool,
}

pub fn inspect_composer(image: &Pixels, layout: &Layout) -> Composer {
    let r = layout.composer;
    let scale = (f64::from(layout.chat.top) / 100.0).clamp(1.0, 3.0);
    let pixels = |v: f64| (v * scale).round_ties_even() as i32;
    let cx = r.right - pixels(40.0);
    let cy = r.bottom - pixels(22.0);
    let hw = pixels(32.0);
    let hh = pixels(12.0);
    if cx - hw < r.left || cy - hh < r.top {
        return Composer::default();
    }
    let (mut dark, mut grey) = (0, 0);
    for y in cy - hh..cy + hh {
        for x in cx - hw..cx + hw {
            let (lo, hi) =
                if x >= 0 && y >= 0 && (x as usize) < image.width && (y as usize) < image.height {
                    let i = (y as usize * image.width + x as usize) * 3;
                    let p = &image.rgb[i..i + 3];
                    (*p.iter().min().unwrap(), *p.iter().max().unwrap())
                } else {
                    (0, 0)
                };
            dark += i32::from(lo < 155);
            grey += i32::from(hi < 235);
        }
    }
    if dark >= 5 || grey >= 5 {
        Composer {
            send: Some((cx as f64, cy as f64)),
            enabled: dark >= 5,
            blank: dark < 5,
        }
    } else {
        Composer::default()
    }
}

pub fn editor_point(layout: &Layout) -> Point {
    (
        f64::from(layout.composer.left + 40),
        f64::from(
            layout.composer.top
                + 60.max((layout.composer.bottom - layout.composer.top).div_euclid(2)),
        ),
    )
}

const TAGS: &[&str] = &["外部", "外都", "夕部", "内部", "內部", "全员", "部门"];
fn ws(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}
fn suffix(text: &str) -> Option<&str> {
    let text = text.trim_end_matches(ws);
    for tag in TAGS {
        if let Some(head) = text.strip_suffix(tag) {
            let mut idx = head.len();
            for (at, ch) in head.char_indices().rev() {
                if !ws(ch) && !"|｜丨".contains(ch) {
                    break;
                }
                idx = at;
            }
            // Python's positive lookbehind needs a preceding non-space character.
            if !head[..idx].is_empty() {
                return Some(&head[..idx]);
            }
            if let Some((at, ch)) = head.char_indices().find(|(_, c)| !ws(*c)) {
                return Some(&head[..at + ch.len_utf8()]);
            }
        }
    }
    None
}

pub fn strip_tag(text: &str) -> &str {
    suffix(text)
        .filter(|v| read_name(v) && norm_name(v).chars().count() >= 2)
        .unwrap_or(text)
}

pub fn name_matches(read: &str, target: &str, prefix: bool, extra: usize) -> bool {
    let (a, b) = (norm_name(read), norm_name(target));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if (prefix && b.starts_with(&a)) || (!prefix && a == b) {
        return true;
    }
    let mut target = b.chars().peekable();
    let mut matched = 0;
    let mut stray = 0;
    for ch in a.chars() {
        if target.peek() == Some(&ch) {
            target.next();
            matched += 1;
        } else {
            // Numbered groups that differ only in their number are different groups: the
            // "27S🏵English答疑3群" row is never "27S💡English【答疑2群】" (AA-052).
            if ch.is_ascii_digit() && target.peek().is_some_and(char::is_ascii_digit) {
                return false;
            }
            stray += 1;
            if stray > extra {
                return false;
            }
        }
    }
    matched >= 4 && (prefix || target.peek().is_none())
}

pub fn title_matches(title: &str, name: &str, groups: &[String]) -> bool {
    let title = if suffix(name).is_none() {
        strip_tag(title)
    } else {
        title
    };
    let (a, b) = (norm_name(title), norm_name(name));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if groups.iter().any(|g| g != name && norm_name(g) == b) {
        return title.trim_matches(ws) == name.trim_matches(ws);
    }
    a == b
        || (name_matches(title, name, false, 2)
            && !groups
                .iter()
                .any(|g| g != name && name_matches(title, g, false, 2)))
}

pub struct OcrRow {
    pub bounds: Rect,
    pub text: String,
    pub confidence: f64,
}
pub fn title_box(layout: &Layout) -> Rect {
    let h = layout.header;
    Rect {
        right: h.left + ((h.right - h.left) as f64 * 0.8) as i32,
        ..h
    }
}
static TAG_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\s\x1c-\x1f]*[|｜丨]?[\s\x1c-\x1f]*(?:外部|外都|夕部|内部|內部|全员|部门)[\s\x1c-\x1f]*$").unwrap()
});

pub fn read_title(rows: &[OcrRow], layout: &Layout) -> String {
    let width = f64::from(layout.header.right - layout.header.left);
    let lines: Vec<_> = rows
        .iter()
        .filter(|r| r.confidence > 0.3 && f64::from(r.bounds.left) < width * 0.4)
        .collect();
    let Some(tallest) = lines.iter().map(|r| r.bounds.bottom - r.bounds.top).max() else {
        return String::new();
    };
    let first = lines
        .iter()
        .filter(|r| f64::from(r.bounds.bottom - r.bounds.top) >= f64::from(tallest) * 0.8)
        .min_by_key(|r| r.bounds.top)
        .unwrap();
    let middle = first.bounds.bottom + first.bounds.top;
    let mut line: Vec<_> = lines
        .into_iter()
        .filter(|r| (r.bounds.bottom + r.bounds.top - middle).abs() <= tallest)
        .collect();
    line.sort_by_key(|r| r.bounds.left);
    let line = line
        .iter()
        .enumerate()
        .filter(|(i, r)| *i == 0 || !TAG_ONLY.is_match(&r.text))
        .map(|(_, r)| r.text.as_str())
        .collect::<String>();
    strip_tag(&line).to_owned()
}

#[cfg(test)]
mod group_name_tests {
    use super::{name_matches, title_matches};

    #[test]
    fn fs_read_025_numbered_groups_differing_in_their_number_never_match() {
        // AA-052: the sidebar row of 3群 was taken for 2群, so 3群's unread badge scheduled 2群
        // and the click on "2群" opened 3群.
        let groups = [
            "27S🌟English答疑1群",
            "27S💡English【答疑2群】",
            "28E🍊English答疑3群",
            "27S🏵English答疑3群",
        ]
        .map(str::to_owned);
        let row = "27SEnglish答疑3群";
        assert!(!name_matches(row, &groups[1], true, 2));
        assert!(name_matches(row, &groups[3], true, 2));
        assert!(!title_matches(row, &groups[1], &groups));
        // OCR noise still matches the right group: a truncated row and a stray extra letter.
        assert!(name_matches("27SEnglish答疑2", &groups[1], true, 2));
        assert!(name_matches("27SEnglishl【答疑2群】", &groups[1], true, 2));
        assert!(title_matches("27SEnglish【答疑2群】", &groups[1], &groups));
    }
}
