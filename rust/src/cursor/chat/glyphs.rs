use super::{Box4, Result, Row, contrast, region};
use image::RgbImage;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub(super) fn join(rows: &[Row]) -> String {
    let mut lines: Vec<(i32, Vec<&str>)> = vec![];
    for (b, s, score) in rows {
        if *score < 0.3 {
            continue;
        }
        if let Some((y, entries)) = lines.last_mut() {
            if (b[1] - *y).abs() <= 8 {
                entries.push(s);
                continue;
            }
        }
        lines.push((b[1], vec![s]));
    }
    lines
        .iter()
        .map(|(_, s)| s.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}
pub(super) fn between(rows: &[Row], t: i32, b: i32) -> Vec<Row> {
    rows.iter()
        .filter(|r| 2 * t <= r.0[1] + r.0[3] && r.0[1] + r.0[3] <= 2 * b)
        .cloned()
        .collect()
}
pub(super) fn name(s: &str) -> String {
    s.split(['@', '＠'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}
pub(super) fn quote(im: &RgbImage, main: [u8; 3], rows: &[Row], top: i32) -> Option<Value> {
    let (w, h) = (im.width() as i32, im.height() as i32);
    if h < 40 || w < 60 {
        return None;
    }
    let diff = |x, y| contrast(im.get_pixel(x as u32, y as u32).0, main);
    let mut span = None;
    for x in 4..40.min(w - 4) {
        let (mut best, mut start, mut run) = (0, 0, 0);
        for y in 0..h {
            run = if (12..=40).contains(&diff(x, y)) {
                run + 1
            } else {
                0
            };
            if run > best {
                best = run;
                start = y - run + 1;
            }
        }
        let both = [(x - 4).max(0), (x + 6).min(w - 1)].into_iter().all(|pos| {
            2 * (start..start + best)
                .filter(|&y| diff(pos, y) >= 12)
                .count()
                > best as usize
        });
        if best >= 24 && !both {
            span = Some((start + top - 4, start + best + top + 4));
            break;
        }
    }
    let (y0, y1) = span?;
    let quoted = between(rows, y0, y1);
    let reply = rows
        .iter()
        .filter(|r| r.0[1] + r.0[3] > 2 * y1)
        .cloned()
        .collect::<Vec<_>>();
    if quoted.is_empty() || reply.is_empty() {
        return None;
    }
    let text = join(&quoted);
    let (head, rest) = text.split_once('\n').unwrap_or((&text, ""));
    let sender = head.trim_end().strip_suffix([':', '：'])?.trim();
    if sender.is_empty() {
        return None;
    }
    static ALIAS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\((.+)\)$").unwrap());
    let short = ALIAS.replace(sender, "");
    let short = short.trim();
    Some(
        json!({"sender":if short.is_empty(){sender}else{short},"text":rest.trim(),"reply":join(&reply)}),
    )
}
pub(super) fn record(
    im: &RgbImage,
    bg: [u8; 3],
    bands: &[(i32, i32)],
    index: usize,
    rows: &[Row],
) -> Option<(usize, i32, i32, String)> {
    let (top, bottom) = bands[index];
    let inside = between(rows, top - 3, bottom + 3);
    // A card's faint border can join its title and preview lines into one band, so the band is
    // read line by line from the top: the first line is the title (AA-044).
    let mut lines = card_lines(&inside);
    let title = lines.first()?.as_str();
    if !(title.ends_with("的聊天记录") || title == "聊天记录") || bg.iter().all(|&v| v > 251)
    {
        return None;
    }
    let l = inside.iter().map(|r| r.0[0]).min()?;
    let mut right = inside.iter().map(|r| r.0[2]).max()?;
    let white = |t, b| {
        im.get_pixel(
            (l - 6).clamp(0, im.width() as i32 - 1) as u32,
            ((t + b) / 2) as u32,
        )
        .0
        .iter()
        .all(|&x| x >= 250)
    };
    if !white(top, bottom) {
        return None;
    }
    let mut last = index;
    for (j, &(t, b)) in bands.iter().enumerate().skip(index + 1) {
        if t - bands[last].1 > 30 || !white(t, b) {
            break;
        }
        let line = between(rows, t - 3, b + 3);
        if !line.is_empty() {
            lines.extend(card_lines(&line));
            right = right.max(line.iter().map(|r| r.0[2]).max().unwrap());
        }
        last = j;
    }
    Some((last, l, right, lines.join("\n")))
}
/// Text of each visual line, top to bottom, with the pieces of a line read left to right.
fn card_lines(rows: &[Row]) -> Vec<String> {
    let mut rows = rows.iter().collect::<Vec<_>>();
    rows.sort_by_key(|r| (r.0[1], r.0[0]));
    let mut lines: Vec<(i32, Vec<&Row>)> = vec![];
    for r in rows {
        match lines.last_mut() {
            Some((y, line)) if r.0[1] - *y <= 8 => line.push(r),
            _ => lines.push((r.0[1], vec![r])),
        }
    }
    lines
        .into_iter()
        .map(|(_, mut line)| {
            line.sort_by_key(|r| r.0[0]);
            line.iter()
                .map(|r| r.1.as_str())
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect()
}
pub(super) fn emojis(
    im: &RgbImage,
    fill: [u8; 3],
    inside: &mut Vec<Row>,
    left: i32,
    top: i32,
) -> Result<bool> {
    let mask = im
        .pixels()
        .map(|p| {
            let v = p.0;
            let ratios = [0, 1, 2].map(|i| f32::from(v[i]) / f32::from(fill[i].max(1)));
            let spread = ratios.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                - ratios.iter().copied().fold(f32::INFINITY, f32::min);
            u8::from(spread > 0.4 && contrast(v, fill) > 40 && *v.iter().max().unwrap() > 90)
        })
        .collect::<Vec<_>>();
    if mask.iter().filter(|&&v| v != 0).take(40).count() < 40 {
        return Ok(false);
    }
    let mut marks: Vec<Box4> =
        region::components(&mask, im.width() as i32, im.height() as i32, 2, None)?
            .into_iter()
            .filter(|c| {
                (12..=64).contains(&c.w)
                    && (12..=64).contains(&c.h)
                    && (0.6..=1.7).contains(&(c.w as f64 / c.h as f64))
                    && c.area >= f64::from(c.w * c.h) * 0.3
            })
            .map(|c| [c.x + left, c.y + top, c.x + c.w + left, c.y + c.h + top])
            .collect();
    if marks.is_empty() {
        return Ok(false);
    }
    marks.sort();
    inside.retain(|r| {
        !marks.iter().any(|b| {
            let (x, y) = (r.0[0] + r.0[2], r.0[1] + r.0[3]);
            2 * (b[0] - 4) <= x && x <= 2 * (b[2] + 4) && 2 * (b[1] - 4) <= y && y <= 2 * (b[3] + 4)
        })
    });
    for b in &mut marks {
        if let Some(line) = inside
            .iter()
            .find(|r| 2 * r.0[1] <= b[1] + b[3] && b[1] + b[3] <= 2 * r.0[3])
        {
            b[1] = line.0[1];
            b[3] = line.0[3];
        }
    }
    inside.extend(marks.into_iter().map(|b| (b, "[表情]".into(), 1.0)));
    inside.sort_by_key(|r| (r.0[1].div_euclid(8), r.0[0]));
    Ok(true)
}
