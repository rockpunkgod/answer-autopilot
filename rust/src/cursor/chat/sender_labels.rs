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
// Parser v8 kept OCR's spelling of an emoji nickname it could not read ("1." for
// "🐽."); from v9 the emoji reading replaces it. A read position saved by v8 still
// knows those lines by the spelling.
const SPELLING_PARSER: u8 = 8;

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
    // Names are read the same way since parser v9. A read position it saved needs no former
    // name, and a former name on a row would hide that row's former text (`read_anchor`).
    let previous = if previous >= 9 { 0 } else { previous };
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
        let mut visuals = ledger::kv(&tx, &unread_key)?.unwrap_or_else(|| json!([]));
        if resolve(&reads, messages, read_previous, &known, &mut stored, &visuals) {
            ledger::put(&tx, &key, &stored)?;
        }
        if !unread.is_empty() && adopt(&unread, messages, previous, &stored, &mut visuals) {
            ledger::put(&tx, &unread_key, &visuals)?;
        }
        tx.commit()?;
    } else {
        let mut stored = json!([]);
        resolve(&reads, messages, read_previous, &Value::Null, &mut stored, &json!([]));
        adopt(&unread, messages, previous, &stored, &mut json!([]));
    }
    Ok(())
}

// `known_as`: the name a read position saved by the previous parser has for these
// lines, when it is not the name they had before the rename.
fn rename(
    read: &Read,
    winner: &str,
    messages: &mut [ChatMessage],
    previous: u8,
    known_as: Option<&str>,
) {
    for &index in &read.bubbles {
        let m = &mut messages[index];
        let old = known_as.unwrap_or(&m.sender).to_owned();
        m.extra["sender_label_merged"] = json!(m.sender.chars().count());
        m.extra.as_object_mut().unwrap().remove("sender_alias");
        m.sender = winner.to_owned();
        if previous != 0 {
            remember(m, &old);
        }
    }
}

fn remember(m: &mut ChatMessage, old: &str) {
    if m.extra.get("previous_observations").is_none() {
        let mut prior = m.record();
        prior["sender_key"] = json!(crate::cursor::fingerprint::visual_sender(old.as_bytes()));
        m.extra["previous_observations"] = json!([prior]);
    }
}

// Entries are [signature, name] or [signature, name, former]: the name a read
// position saved by parser v8 knows these pixels by, where v9 names them otherwise
// (OCR's spelling an emoji reading replaced, or the unread identity v8 gave them).
fn decode_entries(list: &[Value]) -> Vec<(Signature, String, Option<String>)> {
    list.iter()
        .filter_map(|v| {
            Some((
                Signature::decode(v[0].as_str()?)?,
                v[1].as_str()?.to_owned(),
                v[2].as_str().map(str::to_owned),
            ))
        })
        .collect()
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
    let readable = decode_entries(named.as_array().map(Vec::as_slice).unwrap_or_default());
    let saved = decode_entries(entries);
    // Some(None): no reference matches; None: the references disagree or only part
    // of the cluster matches one, so leave the cluster as it is. With the name comes
    // the OCR spelling it replaced, if any.
    type Found = Option<(String, Option<String>)>;
    let lookup = |cluster: &[&Read], refs: &[(Signature, String, Option<String>)]| -> Option<Found> {
        let mut names = BTreeSet::new();
        let mut spelling = None;
        for (sig, name, spelled) in refs {
            let hits = cluster.iter().filter(|r| sig.matches(&r.signature)).count();
            if hits == 0 {
                continue;
            }
            if hits != cluster.len() {
                return None;
            }
            names.insert(name.as_str());
            spelling = spelling.or(spelled.as_deref());
        }
        (names.len() <= 1).then(|| {
            names
                .pop_first()
                .map(|name| (name.to_owned(), spelling.map(str::to_owned)))
        })
    };
    let mut additions = Vec::new();
    for cluster in clusters(unread) {
        let Some(read_name) = lookup(&cluster, &readable) else {
            continue;
        };
        let (winner, spelling) = match read_name {
            Some(found) => found,
            None => match lookup(&cluster, &saved) {
                None => continue,
                Some(Some((name, _))) => (name, None),
                Some(None) => {
                    additions.push(json!([cluster[0].encoded, cluster[0].name]));
                    (cluster[0].name.clone(), None)
                }
            },
        };
        // Parser v8 gave these lines the spelling, not their unread identity.
        let known_as = spelling.as_deref().filter(|_| previous == SPELLING_PARSER);
        for r in cluster.iter().filter(|r| r.name != winner) {
            rename(r, &winner, messages, previous, known_as);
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
    visual: &Value,
) -> bool {
    use crate::cursor::reader_roles::{has_emoji, matches_emoji_read};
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
    // Parser v8 gave lines it could not read an unread identity; its read positions
    // know a line read from v9 on by that identity.
    let unread_names = if previous == SPELLING_PARSER {
        decode_entries(visual.as_array().map(Vec::as_slice).unwrap_or_default())
    } else {
        Vec::new()
    };
    let mut additions = Vec::new();
    let mut changed = false;
    'clusters: for cluster in clusters(reads) {
        let mut found: Option<String> = None;
        let mut spelling: Option<String> = None;
        let mut matched = Vec::new();
        for (sig, index) in &references {
            let Some(name) = entries[*index][1].as_str() else {
                continue;
            };
            let hits = cluster.iter().filter(|r| sig.matches(&r.signature)).count();
            if hits == 0 {
                continue;
            }
            if hits != cluster.len() || found.as_deref().is_some_and(|old| old != name) {
                continue 'clusters;
            }
            matched.push(*index);
            found = Some(name.to_owned());
            spelling = spelling.or_else(|| entries[*index][2].as_str().map(str::to_owned));
        }
        // OCR's spelling of an emoji ("1." for "🐽.") and the emoji read from the same
        // pixels name one nickname: the reading replaces the spelling, saved or read,
        // even where the spelling is a known sender.
        let mut readings: BTreeSet<&str> = cluster
            .iter()
            .map(|r| r.name.as_str())
            .chain(found.as_deref())
            .filter(|&name| has_emoji(name))
            .collect();
        let reading = readings.pop_first().filter(|_| readings.is_empty());
        let spelled = |name: &str| {
            reading.is_some_and(|e| !has_emoji(name) && matches_emoji_read(name, e))
        };
        let upgrade = reading.filter(|_| found.as_deref().is_some_and(spelled));
        if upgrade.is_some() {
            spelling.clone_from(&found);
        }
        // Two known names on these pixels, spellings included: leave them as they are.
        let known_here = cluster
            .iter()
            .map(|r| r.name.as_str())
            .chain(found.as_deref())
            .filter(|name| known.contains(name))
            .collect::<BTreeSet<_>>();
        if known_here.len() > 1 {
            continue;
        }
        let saved = upgrade.or(found.as_deref()).map(str::to_owned);
        let mut known_names = cluster
            .iter()
            .map(|r| r.name.as_str())
            .filter(|&name| !spelled(name))
            .chain(saved.as_deref())
            .filter(|name| known.contains(name))
            .collect::<BTreeSet<_>>();
        let correction = known_names
            .pop_first()
            .filter(|name| saved.as_deref().is_some_and(|old| old != *name))
            .or(upgrade)
            .map(str::to_owned);
        // These lines' name in a read position parser v8 saved, where it differs from
        // the one they had before this frame's renames.
        let known_as = if previous != SPELLING_PARSER {
            None
        } else if spelling.is_some() {
            spelling.clone()
        } else if saved.is_none() {
            let mut names = unread_names
                .iter()
                .filter(|(sig, _, _)| cluster.iter().all(|r| sig.matches(&r.signature)))
                .map(|(_, name, _)| name.as_str())
                .collect::<BTreeSet<_>>();
            names
                .pop_first()
                .filter(|_| names.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        let winner = if let Some(name) = correction.clone().or_else(|| saved.clone()) {
            name
        } else {
            let count = |r: &Read| cluster.iter().filter(|v| v.name == r.name).count();
            let first = |r: &Read| cluster.iter().position(|v| v.name == r.name);
            let winner = cluster
                .iter()
                .copied()
                .filter(|r| !spelled(r.name.as_str()))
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
            additions.push(match &known_as {
                Some(former) => json!([winner.encoded, winner.name, former]),
                None => json!([winner.encoded, winner.name]),
            });
            winner.name.clone()
        };
        for r in &cluster {
            if r.name != winner {
                rename(r, &winner, messages, previous, known_as.as_deref());
            } else if let Some(old) = known_as.as_deref().filter(|old| *old != winner) {
                for &index in &r.bubbles {
                    remember(&mut messages[index], old);
                }
            }
        }
        if let Some(name) = correction {
            for index in matched {
                let Some(entry) = entries[index].as_array_mut() else {
                    continue;
                };
                entry[1] = json!(name);
                if upgrade.is_some()
                    && let Some(old) = &spelling
                {
                    entry.truncate(2);
                    entry.push(json!(old));
                }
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
