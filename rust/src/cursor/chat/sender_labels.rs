//! Match the rendered nickname itself, independently of what OCR called it.
use super::{ChatMessage, Result, contrast};
use crate::cursor::{
    fingerprint::{is_blank_sender, is_visual_sender},
    ledger,
};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use image::{
    Rgb, RgbImage,
    imageops::{FilterType, resize},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

#[cfg(test)]
mod tests;

const HEIGHT: u32 = 20;
const CAP: usize = 300;

pub(super) fn signature(region: &RgbImage, bg: [u8; 3], badge_x: Option<u32>) -> Option<String> {
    // Keep both parts, checked separately so a shared badge cannot mask a
    // different name. If there is no distinct badge, use the entire label.
    let end = badge_x.unwrap_or(region.width());
    let mut name = signature_part(region, bg, 0, end)?;
    if let Some(x) = badge_x {
        name.push(':');
        name.push_str(&signature_part(region, bg, x, region.width())?);
    }
    Some(name)
}

fn signature_part(region: &RgbImage, bg: [u8; 3], start: u32, end: u32) -> Option<String> {
    let (mut left, mut top, mut right, mut bottom) = (end, region.height(), 0, 0);
    let mut peak = 0;
    for (x, y, p) in region.enumerate_pixels() {
        if (start..end).contains(&x) && contrast(p.0, bg) >= 24 {
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
            peak = peak.max(contrast(p.0, bg));
        }
    }
    if right < left || bottom < top {
        return None;
    }
    let (w, h) = (right - left + 1, bottom - top + 1);
    if w < 3 || h < 6 || w > 600 {
        return None;
    }
    let ink = RgbImage::from_fn(w + 2, h + 2, |x, y| {
        if x == 0 || y == 0 || x > w || y > h {
            return Rgb([0; 3]);
        }
        let p = region.get_pixel(left + x - 1, top + y - 1);
        Rgb(std::array::from_fn(|i| {
            (u16::from(p[i].abs_diff(bg[i])) * 255 / u16::from(peak)) as u8
        }))
    });
    // Estimate the fractional extent of each antialiased outer stroke. Integer
    // bounding boxes alone can shift a whole small character by half a pixel.
    let level = |x, y| f32::from(*ink.get_pixel(x, y).0.iter().max().unwrap()) / 255.;
    let column = |x| (1..=h).map(|y| level(x, y)).fold(0., f32::max);
    let row = |y| (1..=w).map(|x| level(x, y)).fold(0., f32::max);
    let x0 = 1.5 - column(1);
    let y0 = 1.5 - row(1);
    let fw = w as f32 - 0.5 + column(w) - x0;
    let fh = h as f32 - 0.5 + row(h) - y0;
    let width = (fw / fh * HEIGHT as f32).round() as u32;
    if !(3..=384).contains(&width) {
        return None;
    }
    let normalized = RgbImage::from_fn(width, HEIGHT, |x, y| {
        image::imageops::interpolate_bilinear(
            &ink,
            x0 + (x as f32 + 0.5) * fw / width as f32,
            y0 + (y as f32 + 0.5) * fh / HEIGHT as f32,
        )
        .unwrap()
    });
    Some(STANDARD_NO_PAD.encode(image::imageops::blur(&normalized, 0.8).as_raw()))
}

struct Signature {
    ink: RgbImage,
    badge: Option<RgbImage>,
}
impl Signature {
    fn decode(encoded: &str) -> Option<Self> {
        let part = |s| {
            let pixels = STANDARD_NO_PAD.decode(s).ok()?;
            let width = u32::try_from(pixels.len()).ok()? / (HEIGHT * 3);
            if !(3..=384).contains(&width) || pixels.len() != (width * HEIGHT * 3) as usize {
                return None;
            }
            RgbImage::from_raw(width, HEIGHT, pixels)
        };
        let (ink, badge) = match encoded.split_once(':') {
            Some((name, tag)) => (part(name)?, Some(part(tag)?)),
            None => (part(encoded)?, None),
        };
        Some(Self { ink, badge })
    }

    fn matches(&self, other: &Self) -> bool {
        Self::same_ink(&self.ink, &other.ink)
            && match (&self.badge, &other.badge) {
                (Some(a), Some(b)) => Self::same_ink(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    fn same_ink(a: &RgbImage, b: &RgbImage) -> bool {
        let width = a.width().min(b.width());
        if a.width().abs_diff(b.width()) > 1 + width / 24 {
            return false;
        }
        if a == b {
            return true;
        }
        let scaled;
        let (a, b) = if a.width() == b.width() {
            (a, b)
        } else {
            let (small, large) = if a.width() == width { (a, b) } else { (b, a) };
            scaled = resize(large, width, HEIGHT, FilterType::Triangle);
            (small, &scaled)
        };
        // Check both total ink and each 4x4 patch so a shared prefix cannot hide
        // one changed stroke, even in a long name.
        let (mut diff, mut mass) = (0u32, 0u32);
        for y in (0..HEIGHT).step_by(4) {
            for x in (0..width).step_by(4) {
                let (mut local, mut weight) = (0u32, 0u32);
                for yy in y..y + 4 {
                    for xx in x..(x + 4).min(width) {
                        for (&v, &w) in a.get_pixel(xx, yy).0.iter().zip(&b.get_pixel(xx, yy).0) {
                            local += u32::from(v.abs_diff(w));
                            weight += u32::from(v.max(w));
                        }
                    }
                }
                if local > weight / 4 + 180 {
                    return false;
                }
                diff += local;
                mass += weight;
            }
        }
        diff * 100 <= mass * 9
    }
}

struct Read {
    y: i64,
    score: f64,
    name: String,
    encoded: String,
    signature: Signature,
    bubbles: Vec<usize>,
}

pub(super) fn finish(
    messages: &mut [ChatMessage],
    previous: u8,
    group: Option<(&Path, &str)>,
) -> Result<()> {
    // Read nicknames and lines OCR could not read are resolved apart: an unread line
    // can take a read name, never give one.
    let (mut reads, mut unread): (Vec<Read>, Vec<Read>) = (Vec::new(), Vec::new());
    for (index, m) in messages.iter_mut().enumerate() {
        let Some(label) = m.extra.as_object_mut().and_then(|o| o.remove("_label")) else {
            continue;
        };
        if m.side != "left" || m.sender_cut || m.sender.is_empty() || is_blank_sender(&m.sender) {
            continue;
        }
        let list = if is_visual_sender(&m.sender) {
            &mut unread
        } else {
            &mut reads
        };
        let Some(y) = label[0].as_i64() else { continue };
        if let Some(last) = list.last_mut().filter(|r| r.y == y) {
            last.bubbles.push(index);
            continue;
        }
        let Some(encoded) = label[2].as_str() else {
            continue;
        };
        if let Some(signature) = Signature::decode(encoded) {
            list.push(Read {
                y,
                score: label[1].as_f64().unwrap_or(0.),
                name: m.sender.clone(),
                encoded: encoded.into(),
                signature,
                bubbles: vec![index],
            });
        }
    }
    if reads.is_empty() && unread.is_empty() {
        return Ok(());
    }
    // V6 and V7 already resolved read names; unread lines are resolved from V8.
    let read_previous = if matches!(previous, 6 | 7) {
        0
    } else {
        previous
    };
    if let Some((path, group)) = group {
        // One short transaction after OCR of the title-checked frame. The first
        // boundary capture and a later intake see the same binding, even after restart.
        let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = format!("sender_labels:{group}");
        let unread_key = format!("sender_visuals:{group}");
        let known = ledger::kv(&tx, &format!("senders:{group}"))?.unwrap_or_default();
        let mut stored = ledger::kv(&tx, &key)?.unwrap_or_else(|| json!([]));
        if resolve(&reads, messages, read_previous, &known, &mut stored) {
            ledger::put(&tx, &key, &stored)?;
        }
        if !unread.is_empty() {
            let mut visuals = ledger::kv(&tx, &unread_key)?.unwrap_or_else(|| json!([]));
            if adopt(&unread, messages, previous, &stored, &mut visuals) {
                ledger::put(&tx, &unread_key, &visuals)?;
            }
        }
        tx.commit()?;
    } else {
        let mut stored = json!([]);
        resolve(&reads, messages, read_previous, &Value::Null, &mut stored);
        adopt(&unread, messages, previous, &stored, &mut json!([]));
    }
    Ok(())
}

fn rename(read: &Read, winner: &str, messages: &mut [ChatMessage], previous: u8) {
    for &index in &read.bubbles {
        let m = &mut messages[index];
        let old_key = (previous != 0 && m.extra.get("previous_observations").is_none())
            .then(|| crate::cursor::fingerprint::visual_sender(m.sender.as_bytes()));
        m.extra["sender_label_merged"] = json!(m.sender.chars().count());
        m.extra.as_object_mut().unwrap().remove("sender_alias");
        m.sender = winner.to_owned();
        if let Some(key) = old_key {
            let mut prior = m.record();
            prior["sender_key"] = json!(key);
            m.extra["previous_observations"] = json!([prior]);
        }
    }
}

fn clusters(reads: &[Read]) -> Vec<Vec<&Read>> {
    let mut groups: Vec<Vec<&Read>> = Vec::new();
    for read in reads {
        if let Some(cluster) = groups
            .iter_mut()
            .find(|c| c.iter().all(|r| r.signature.matches(&read.signature)))
        {
            cluster.push(read);
        } else {
            groups.push(vec![read]);
        }
    }
    groups
}

/// A nickname line OCR could not read gets a pixel identity, exact to the crop, so the
/// same student could come back under several. Match the rendered nickname instead:
/// first the name the group's read lines saved for it, else the unread identity first
/// stored for it. An unread identity is never written to the read names' store.
fn adopt(
    unread: &[Read],
    messages: &mut [ChatMessage],
    previous: u8,
    named: &Value,
    visual: &mut Value,
) -> bool {
    let Some(entries) = visual.as_array_mut() else {
        return false;
    };
    let decode = |list: &[Value]| -> Vec<(Signature, String)> {
        list.iter()
            .filter_map(|v| {
                Some((
                    Signature::decode(v[0].as_str()?)?,
                    v[1].as_str()?.to_owned(),
                ))
            })
            .collect()
    };
    let readable = decode(named.as_array().map(Vec::as_slice).unwrap_or_default());
    let saved = decode(entries);
    // Some(None): no reference matches; None: the references disagree or only part
    // of the cluster matches one, so leave the cluster as it is.
    let lookup = |cluster: &[&Read], refs: &[(Signature, String)]| -> Option<Option<String>> {
        let mut names = BTreeSet::new();
        for (sig, name) in refs {
            let hits = cluster.iter().filter(|r| sig.matches(&r.signature)).count();
            if hits == 0 {
                continue;
            }
            if hits != cluster.len() {
                return None;
            }
            names.insert(name.as_str());
        }
        (names.len() <= 1).then(|| names.pop_first().map(str::to_owned))
    };
    let mut additions = Vec::new();
    for cluster in clusters(unread) {
        let Some(read_name) = lookup(&cluster, &readable) else {
            continue;
        };
        let winner = match read_name {
            Some(name) => name,
            None => match lookup(&cluster, &saved) {
                None => continue,
                Some(Some(name)) => name,
                Some(None) => {
                    additions.push(json!([cluster[0].encoded, cluster[0].name]));
                    cluster[0].name.clone()
                }
            },
        };
        for r in cluster.iter().filter(|r| r.name != winner) {
            rename(r, &winner, messages, previous);
        }
    }
    if additions.is_empty() {
        return false;
    }
    entries.extend(additions);
    entries.drain(..entries.len().saturating_sub(CAP));
    true
}

fn resolve(
    reads: &[Read],
    messages: &mut [ChatMessage],
    previous: u8,
    known: &Value,
    stored: &mut Value,
) -> bool {
    let Some(entries) = stored.as_array_mut() else {
        return false;
    };
    let references: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, v)| Some((Signature::decode(v[0].as_str()?)?, i)))
        .collect();
    let known: BTreeSet<_> = known
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut additions = Vec::new();
    let mut changed = false;
    'clusters: for cluster in clusters(reads) {
        let mut saved = None;
        let mut matched = Vec::new();
        for (sig, index) in &references {
            let Some(name) = entries[*index][1].as_str() else {
                continue;
            };
            let hits = cluster.iter().filter(|r| sig.matches(&r.signature)).count();
            if hits == 0 {
                continue;
            }
            if hits != cluster.len() || saved.is_some_and(|old| old != name) {
                continue 'clusters;
            }
            matched.push(*index);
            saved = Some(name);
        }
        let mut known_names = cluster
            .iter()
            .map(|r| r.name.as_str())
            .chain(saved)
            .filter(|name| known.contains(name))
            .collect::<BTreeSet<_>>();
        if known_names.len() > 1 {
            continue;
        }
        let correction = known_names
            .pop_first()
            .filter(|name| saved.is_some_and(|old| old != *name));
        let winner = if let Some(name) = correction.or(saved) {
            name
        } else {
            let count = |r: &Read| cluster.iter().filter(|v| v.name == r.name).count();
            let first = |r: &Read| cluster.iter().position(|v| v.name == r.name);
            let winner = cluster
                .iter()
                .copied()
                .rev()
                .max_by(|a, b| {
                    known
                        .contains(a.name.as_str())
                        .cmp(&known.contains(b.name.as_str()))
                        .then_with(|| a.score.total_cmp(&b.score))
                        .then_with(|| count(a).cmp(&count(b)))
                        .then_with(|| first(b).cmp(&first(a)))
                })
                .unwrap();
            additions.push(json!([winner.encoded, winner.name]));
            &winner.name
        };
        for r in cluster.iter().filter(|r| r.name != winner) {
            rename(r, winner, messages, previous);
        }
        if let Some(name) = correction {
            let name = json!(name);
            for index in matched {
                entries[index][1] = name.clone();
            }
            changed = true;
        }
    }
    if additions.is_empty() {
        return changed;
    }
    entries.extend(additions);
    entries.drain(..entries.len().saturating_sub(CAP));
    true
}
