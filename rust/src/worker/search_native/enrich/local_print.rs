//! 本机印刷层只作补充。保留原图、批改和无法确认的原行。
use super::super::journal;
use answer_vision::{detector::PageOcr, paper, photos, print_layer};
use image::{ImageReader, RgbImage};
use regex::Regex;
use serde_json::{Value, json};
use std::{io::Cursor, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

#[path = "../../../../shared/sequence.rs"]
mod sequence;
use sequence::Matcher;

const SIDE: u32 = 2200;

// Retain pixels only for this page's OCR and optional search. The cross-ticket
// cache contains independent text, never RGB buffers or an acceptance decision.
pub(super) struct Page<'a> {
    bytes: &'a [u8],
    hash: &'a str,
    photo: std::cell::OnceCell<Option<RgbImage>>,
    layer: std::cell::OnceCell<Option<print_layer::Layer>>,
    safe_image: bool,
    angle: Option<u16>,
}

static PRINT: LazyLock<paper::ReadCache<Value>> = LazyLock::new(Default::default);
impl<'a> Page<'a> {
    pub(super) fn new(bytes: &'a [u8], hash: &'a str) -> Self {
        Self {
            bytes,
            hash,
            photo: Default::default(),
            layer: Default::default(),
            safe_image: false,
            angle: paper::known_angle(bytes),
        }
    }
    fn original(&self) -> Option<&RgbImage> {
        self.photo
            .get_or_init(|| {
                bounded_page(self.bytes, SIDE).map(|p| paper::orient_print(p, self.angle))
            })
            .as_ref()
    }
    fn separated(&self) -> Option<&print_layer::Layer> {
        self.layer
            .get_or_init(|| print_layer::separate(self.original()?).ok()?)
            .as_ref()
    }
    pub(super) fn search_view(&self) -> Option<(&RgbImage, &'static str)> {
        if self.safe_image
            && let Some(layer) = self.separated()
        {
            return Some((&layer.page, "本机去笔迹"));
        }
        Some((self.original()?, "本机明暗调整"))
    }
    pub(super) fn hash(&self) -> Option<&str> {
        (journal::sha(self.bytes) == self.hash).then_some(self.hash)
    }
    pub(super) fn read(&mut self, ocr: &mut PageOcr, original: &str) -> Option<Value> {
        // An intake reading may have expired while the question waited.
        // Measure the raw page before separating it, also on a cache miss.
        if self.angle.is_none() && !original.trim().is_empty() {
            let angle = ocr.orientation(self.original()?).ok()?;
            self.apply_angle(angle);
        }
        let upright = self.angle.is_some();
        self.read_with(&PRINT, original, |page| {
            paper::print_text(ocr, upright, page).ok()
        })
    }

    fn apply_angle(&mut self, angle: u16) {
        debug_assert!(self.angle.is_none());
        self.angle = Some(angle);
        self.layer.take();
        if let Some(Some(page)) = self.photo.take() {
            let _ = self.photo.set(Some(paper::orient_print(page, self.angle)));
        }
    }

    fn read_with(
        &mut self,
        cache: &paper::ReadCache<Value>,
        original: &str,
        read: impl FnOnce(&RgbImage) -> Option<String>,
    ) -> Option<Value> {
        self.safe_image = false;
        if original.trim().is_empty() || self.hash().is_none() {
            return None;
        }
        let identity = format!("{}:{:?}", self.hash, self.angle);
        let mut layer = cache
            .read(identity.as_bytes(), |_| Ok(self.extract(read)))
            .ok()??;
        let observed = layer["text"].as_str()?;
        // No upload of a cleaned raster when the OCR lost a number, option,
        // negation or cue. A new search can only adjust the original lighting.
        if observed == original.trim() {
            // Equal OCR can also mean that a decorative or printed mark
            // was missed twice. Only adjust lighting in this case.
            return None;
        }
        if preserves(original, observed) {
            // A blue printed symbol can have the same geometry as a blue
            // correction. Keep the original pixels for an external retry.
            self.safe_image = !matches!(layer["ink_colour"].as_str(), Some("蓝" | "多色"));
        } else {
            layer["text"] = reconcile(original, observed)?.into();
            layer["partial"] = true.into();
        }
        Some(layer)
    }
    fn extract(&self, read: impl FnOnce(&RgbImage) -> Option<String>) -> Option<Value> {
        let layer = self.separated()?;
        let text = read(&layer.page)?;
        let text = text.trim();
        (!text.is_empty() && !text.contains('\u{fffd}')).then(|| {
            json!({
                "reader":"本地印刷层","status":"CLEANED","text":text,"original_sha256":self.hash,
                "ink_colour":layer.colour,"mark_count":layer.marks,"dark_marks":layer.dark_marks,
                "print_preservation_verified":false
            })
        })
    }
}

pub(super) fn reread(ocr: &mut PageOcr, bytes: &[u8], hash: &str, original: &str) -> Option<Value> {
    Page::new(bytes, hash).read(ocr, original)
}

#[cfg(test)]
fn with_cache(
    cache: &paper::ReadCache<Value>,
    bytes: &[u8],
    hash: &str,
    original: &str,
    read: impl FnOnce(&RgbImage) -> Option<String>,
) -> Option<Value> {
    Page::new(bytes, hash).read_with(cache, original, read)
}

fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    let (w, h) = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w.min(h) == 0
        || w.max(h) > w.min(h).saturating_mul(8)
        || u64::from(w) * u64::from(h) > 20_000_000
    {
        return None;
    }
    Some((w, h))
}

pub(super) fn supported(bytes: &[u8]) -> bool {
    dimensions(bytes).is_some()
}

fn bounded_page(bytes: &[u8], side: u32) -> Option<RgbImage> {
    dimensions(bytes)?;
    let img = photos::decode(bytes).ok()?;
    Some(if img.width().max(img.height()) <= side {
        img
    } else {
        photos::thumbnail(&img, side)
    })
}

#[cfg(test)]
fn frame(bytes: &[u8]) -> Option<print_layer::Layer> {
    print_layer::separate(&bounded_page(bytes, SIDE)?).ok()?
}

fn same_numbers(original: &str, observed: &str) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new("[0-9]+").unwrap());
    let a = original.nfkc().collect::<String>();
    let b = observed.nfkc().collect::<String>();
    NUMBER
        .find_iter(&a)
        .map(|m| m.as_str())
        .eq(NUMBER.find_iter(&b).map(|m| m.as_str()))
}

// Keep changed numbers and options exactly as photographed. Match a
// complete printed line between two unique word anchors, never a candidate
// paper. If digits differ elsewhere, require an independent neighbour too.
fn reconcile(original: &str, observed: &str) -> Option<String> {
    if original.len() > 40_000 || observed.len() > 40_000 || original == observed {
        return None;
    }
    let numbers_match = same_numbers(original, observed);
    let before = original.lines().collect::<Vec<_>>();
    let after = observed.lines().collect::<Vec<_>>();
    fn index(lines: &[&str]) -> std::collections::HashMap<(String, String), Option<usize>> {
        let mut index = std::collections::HashMap::new();
        for (i, line) in lines.iter().enumerate() {
            let words: Vec<_> = line
                .split(|c: char| !c.is_ascii_alphabetic())
                .filter(|w| w.len() >= 3)
                .collect();
            if words.len() < 6 {
                continue;
            }
            let key = (
                words[..2].join(" ").to_ascii_lowercase(),
                words[words.len() - 2..].join(" ").to_ascii_lowercase(),
            );
            index
                .entry(key)
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
        }
        index
    }
    let src = index(&before);
    let other = index(&after);
    let mut result = before.clone();
    let mut changed = false;
    for (key, line) in src {
        let (Some(i), Some(Some(j))) = (line, other.get(&key).copied()) else {
            continue;
        };
        let (old, new) = (before[i], after[j]);
        if old == new || !preserves(old, new) {
            continue;
        }
        if !numbers_match {
            // No correction to a numbered or multiple-choice line if this
            // reading disagrees about the numbering anywhere on the page.
            if old
                .chars()
                .chain(new.chars())
                .any(|c| c.is_numeric() || c == '_')
                || old.bytes().filter(u8::is_ascii_alphabetic).count() < 40
            {
                continue;
            }
            let adjacent = [-1isize, 1].into_iter().any(|d| {
                use crate::cursor::fingerprint::{shared_run, text_key};
                let (Some(a), Some(b)) = (
                    i.checked_add_signed(d).and_then(|k| before.get(k)),
                    j.checked_add_signed(d).and_then(|k| after.get(k)),
                ) else {
                    return false;
                };
                if a.len() > 1200 || b.len() > 1200 || !same_numbers(a, b) {
                    return false;
                }
                let (a, b) = (text_key(a), text_key(b));
                a.bytes().filter(u8::is_ascii_alphabetic).count() >= 24 && shared_run(&a, &b) >= 24
            });
            if !adjacent {
                continue;
            }
        }
        changed = true;
        result[i] = new;
    }
    if !changed {
        return None;
    }
    let result = result.join("\n");
    preserves(original, &result).then_some(result)
}

fn fully_aligned(raw: &str, candidate: &Value) -> bool {
    let Some(number) = candidate["questions"][0]["number"].as_str() else {
        return false;
    };
    let aligned = super::align::align(candidate, raw);
    let anchor = &aligned["anchors"][number];
    anchor["number"] == number
        && ["A", "B", "C", "D"]
            .iter()
            .all(|letter| anchor["labels"][*letter] == *letter)
}

// Intake already uses the full-sized original. A second lookup in that
// cache is not an independent visual reading. Use another scale and its own
// byte-keyed cache. Never reuse the page-specific match decision.
fn second_scale(page: &RgbImage) -> u32 {
    page.width().max(page.height()).min(SIDE).saturating_mul(4) / 5
}
pub(super) fn alternate(ocr: &mut PageOcr, bytes: &[u8]) -> Option<String> {
    static SECOND: LazyLock<paper::ReadCache<String>> = LazyLock::new(Default::default);
    reread_at_scale(&SECOND, bytes, |image, side| {
        paper::photo_text(ocr, image, side).ok()
    })
}
fn reread_at_scale(
    cache: &paper::ReadCache<String>,
    bytes: &[u8],
    read: impl FnOnce(&RgbImage, u32) -> Option<String>,
) -> Option<String> {
    cache
        .read(bytes, |raw| {
            if !supported(raw) {
                return Ok(None);
            }
            let img = photos::decode(raw)?;
            let side = second_scale(&img);
            if side < 256
                || img.width().min(img.height()).saturating_mul(8) < img.width().max(img.height())
            {
                return Ok(None);
            }
            Ok(read(&img, side).filter(|t| !t.trim().is_empty() && !t.contains('\u{fffd}')))
        })
        .ok()?
}

// Only a unique, complete edition gives a useful independent check. Never feed
// its text or answers to OCR, and do not use an edition as the transcription.
pub(super) fn eligible_edition(raw: &str, candidates: &[Value]) -> bool {
    use crate::worker::marking::local_choice::single;
    let [candidate] = candidates else {
        return false;
    };
    let text = super::text(candidate, "text");
    if raw.trim().is_empty()
        || candidate["text_structure_complete"] != true
        || !candidate["missing_fields"]
            .as_array()
            .is_some_and(Vec::is_empty)
        || super::text(candidate, "hint_id").is_empty()
        || text.len() > 12_000
        || raw.len() > 12_000
    {
        return false;
    }
    single(text).is_some_and(|page| {
        page["questions"] == candidate["questions"]
            && page["passage"] == candidate["passage"]
            && preserves(raw, text)
            && single(raw).is_some_and(|old| old["questions"] == page["questions"])
            && fully_aligned(raw, candidate)
    })
}

pub(super) fn confirms_edition(raw: &str, recovered: &str, candidates: &[Value]) -> bool {
    let [candidate] = candidates else {
        return false;
    };
    let same = super::text(candidate, "text")
        .split_whitespace()
        .eq(recovered.split_whitespace());
    same && preserves(raw, recovered)
        && crate::worker::marking::local_choice::single(recovered).is_some_and(|page| {
            page["questions"] == candidate["questions"] && page["passage"] == candidate["passage"]
        })
        && fully_aligned(recovered, candidate)
        && super::matching::confirm(recovered, candidates).0.len() == 1
}

fn options_unchanged(raw: &str, layer: &str) -> bool {
    use crate::worker::search_native::provider::projection;
    // Label counts can survive removal or exchanging the bodies of two options.
    // Compare every complete block from the original, including its printed stem.
    if !raw.contains('A') || !raw.contains('D') {
        return true;
    }
    let first = projection::structure(raw);
    if !first["questions"]
        .as_array()
        .is_some_and(|qs| !qs.is_empty())
    {
        return true;
    }
    let second = projection::structure(layer);
    first["questions"] == second["questions"]
}

pub(super) fn preserves(original: &str, text: &str) -> bool {
    if original.len() > 40_000 || text.len() > 40_000 {
        return false;
    }
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z]{2,}").unwrap());
    let normalize = |s: &str| s.nfkc().collect::<String>().to_ascii_lowercase();
    let old = normalize(original);
    let new = normalize(text);
    // 保留行内题号、选项标识和否定词的顺序与重复次数，短词丢失会改变题意。
    fn anchors(s: &str) -> impl Iterator<Item = &str> {
        static ANCHOR: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[0-9]+|\b[a-g][.、)]|n['’]t").unwrap());
        ANCHOR.find_iter(s).map(|m| m.as_str())
    }
    fn cues(s: &str) -> impl Iterator<Item = &str> {
        // OCR often attaches underscores and Chinese punctuation to words.
        s.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| {
            (w.len() == 1 && *w != "x")
                || matches!(
                    *w,
                    "no" | "not"
                        | "cannot"
                        | "never"
                        | "except"
                        | "least"
                        | "false"
                        | "incorrect"
                        | "none"
                        | "neither"
                        | "nor"
                        | "without"
                        | "unless"
                        | "hardly"
                        | "scarcely"
                        | "rarely"
                        | "seldom"
                        | "nothing"
                        | "nobody"
                        | "nowhere"
                        | "only"
                        | "always"
                        | "all"
                        | "wrong"
                        | "true"
                        | "correct"
                        | "most"
                        | "few"
                        | "less"
                        | "more"
                )
        })
    }
    if old == new
        || !cues(&old).eq(cues(&new))
        || new.trim().is_empty()
        || new.contains('\u{fffd}')
        || !anchors(&old).eq(anchors(&new))
        || !options_unchanged(original, text)
    {
        return false;
    }

    // Include one-letter words, fill-in rules and printed cues. An otherwise
    // near-identical transcript may change the answer by losing only "a".
    static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\p{Han}]|\b[a-gi]\b|_+|[（(]\s*[a-z]+(?:\s+[a-z]+){0,3}\s*[)）]").unwrap()
    });
    let protected = |s: &str| {
        PROTECTED
            .find_iter(s)
            .map(|m| m.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    if protected(&old) != protected(&new) {
        return false;
    }
    // The structured parser only sees complete A-D blocks. Preserve partial
    // options too, including single labelled lines on the following page.
    fn partial_options(s: &str) -> Vec<&str> {
        static LABEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?:^|[^A-Za-z])[A-G]\s*[.、):]\s*").unwrap());
        // Keep the text following a partial option, including wrapped lines.
        // When the next printed question is unclear, keep the whole tail.
        LABEL
            .find(s)
            .map(|m| s[m.start()..].trim())
            .into_iter()
            .collect()
    }
    let old_options = original.nfkc().collect::<String>();
    let new_options = text.nfkc().collect::<String>();
    if partial_options(&old_options) != partial_options(&new_options) {
        return false;
    }
    // 按完整英文词的顺序核对双向覆盖，长页也限制绝对损失和新增字母数。
    fn words(s: &str) -> Vec<&str> {
        WORD.find_iter(s).map(|m| m.as_str()).collect()
    }
    let body = Matcher::from_parts(words(&old), words(&new), false);
    let letters = |ws: &[&str]| ws.iter().map(|w| w.len()).sum::<usize>();
    let kept = body
        .blocks()
        .into_iter()
        .map(|(i, _, n)| letters(&body.a[i..i + n]))
        .sum::<usize>();
    let total = letters(&body.a).max(letters(&body.b));
    if body.a.len().min(body.b.len()) < 6
        || kept < 30
        || kept * 100 < 85 * total
        || total - kept > 40
    {
        return false;
    }
    // 孤立字母、符号和非英文文字也要对齐，避免旧杂字的删除掩盖新增乱码。
    let rest = |s: &str| {
        WORD.replace_all(s, "")
            .split_whitespace()
            .collect::<String>()
    };
    let other = Matcher::new(&rest(&old), &rest(&new), false);
    let shared = other.blocks().iter().map(|b| b.2).sum::<usize>();
    other.b.len() - shared <= 4 && (body.a != body.b || shared < other.a.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use answer_vision::clean_png::rgb_png;
    use image::Rgb;

    const RAW: &str = "２１. The X children walked through the garden.\n22. What did they find?";
    const CLEAN: &str = "21. The children walked through the garden.\n22. What did they find?";

    fn sheet() -> RgbImage {
        RgbImage::from_fn(400, 300, |x, y| {
            if (120..360).contains(&x) && x % 16 < 11 && (80..220).contains(&y) && y % 32 < 8 {
                Rgb([24; 3])
            } else {
                Rgb([248; 3])
            }
        })
    }

    fn mark(page: &mut RgbImage) {
        for i in 0..60 {
            for d in 0..3 {
                page.put_pixel(30 + i, 100 + i + d, Rgb([210, 25, 35]));
                page.put_pixel(89 - i, 100 + i + d, Rgb([210, 25, 35]));
            }
        }
    }

    fn from_bytes(
        bytes: &[u8],
        hash: &str,
        original: &str,
        read: impl FnOnce(&RgbImage) -> Option<String>,
    ) -> Option<Value> {
        with_cache(&Default::default(), bytes, hash, original, read)
    }

    #[test]
    fn fs_vision_069_print_layer_removes_mixed_ink_without_erasing_nearby_glyphs() {
        let mut page = sheet();
        mark(&mut page);
        for x in 40..100 {
            for d in 0..3 {
                page.put_pixel(x, 32 + (x - 40) / 2 + d, Rgb([21, 45, 196]));
            }
        }
        for x in 20..112 {
            page.put_pixel(x, 98, Rgb([16; 3]));
        }
        let before = page.clone();
        let v = print_layer::separate(&page).unwrap().unwrap();
        assert_eq!(v.colour, "多色");
        assert!(v.page[(60, 130)][1] > 185);
        assert!(v.page[(70, 48)][0] > 190);
        for x in 20..112 {
            assert_eq!(v.page[(x, 98)], before[(x, 98)]);
        }
        assert_eq!(page, before);
    }

    #[test]
    fn fs_vision_070_preserve_filling_rules_and_circled_print_when_removing_dark_strokes() {
        let mut page = sheet();
        let black = Rgb([20; 3]);
        for y in 82..94 {
            for x in 57..63 {
                page.put_pixel(x, y, black);
            }
        }
        for y in 60i32..118 {
            for x in 32i32..88 {
                let rad = (x - 60).pow(2) + (y - 88).pow(2);
                if (18 * 18..=20 * 20).contains(&rad) {
                    page.put_pixel(x as u32, y as u32, black)
                }
            }
        }
        for x in 35..104 {
            page.put_pixel(x, 214, black);
        }
        for n in 0..=18 {
            for d in 0..3 {
                page.put_pixel(56 + n / 2 + d, 196 + n, black);
                page.put_pixel(75 - n / 2 + d, 196 + n, black);
            }
        }
        // A short printed number above the rule must be left alone.
        for y in 201..209 {
            for x in 42..46 {
                page.put_pixel(x, y, black);
            }
        }
        let bytes = rgb_png(&page).unwrap();
        let layer = frame(&bytes).unwrap();
        assert_eq!(layer.dark_marks, 2);
        let rotated = rgb_png(&image::imageops::rotate90(&page)).unwrap();
        let digest = journal::sha(&rotated);
        let mut tilted = Page::new(&rotated, &digest);
        assert_ne!(tilted.original(), Some(&page));
        tilted.apply_angle(90);
        assert_eq!(tilted.original(), Some(&page));
        assert_eq!(tilted.separated().unwrap().page, layer.page);
        assert_eq!(tilted.search_view().unwrap().0, &page);
        assert_eq!(layer.page[(60, 88)], black);
        assert_eq!(layer.page[(44, 205)], black);
        assert!(layer.page[(60, 69)][0] > 185);
        assert!(layer.page[(58, 198)][0] > 185);
        for x in 35..104 {
            assert_eq!(layer.page[(x, 214)], black);
        }
        assert_eq!(layer.page[(130, 86)], page[(130, 86)]);
        // A printed border, isolated O or normal underline is not a pen stroke.
        let mut form = sheet();
        for x in 30..100 {
            for y in [30, 94] {
                form.put_pixel(x, y, black);
            }
        }
        for y in 30..95 {
            for x in [30, 99] {
                form.put_pixel(x, y, black);
            }
        }
        for x in 35..104 {
            form.put_pixel(x, 214, black);
        }
        assert!(print_layer::separate(&form).unwrap().is_none());
        let mut capital = sheet();
        for x in 35..104 {
            capital.put_pixel(x, 214, black);
        }
        for x in 56..71 {
            capital.put_pixel(x, 196, black);
        }
        for y in 196..214 {
            capital.put_pixel(63, y, black);
        }
        assert!(print_layer::separate(&capital).unwrap().is_none());
        for x in 56..71 {
            capital.put_pixel(x, 196, Rgb([255; 3]));
        }
        for x in [63, 80] {
            for dx in x - 3..=x + 3 {
                capital.put_pixel(dx, 196, black);
            }
            for y in 196..214 {
                capital.put_pixel(x, y, black);
            }
        }
        assert!(print_layer::separate(&capital).unwrap().is_none());
        capital.put_pixel(62, 204, black);
        assert!(print_layer::separate(&capital).unwrap().is_none());
        let mut blue = sheet();
        for x in 35..104 {
            blue.put_pixel(x, 214, Rgb([21, 45, 196]));
        }
        assert!(print_layer::separate(&blue).unwrap().is_none());
    }

    #[test]
    fn fs_vision_071_short_cues_and_incomplete_options_survive_local_rereads() {
        for (raw, word, other) in [
            (
                "The children should not____ the library books during their summer holiday.",
                "not____",
                "____",
            ),
            (
                "The children learned about their village library after dinner. T T ____",
                "T T ",
                "",
            ),
            (
                "The children cannot borrow storybooks from the public library after dinner.",
                "cannot",
                "can",
            ),
            (
                "The children met near the garden gate in the afternoon. 下列说法不正确的是",
                "不正确",
                "正确",
            ),
            (
                "The children met near the garden gate in the afternoon.\nＢ．Buy books.",
                "Buy",
                "Sell",
            ),
            (
                "The children met near the garden gate in the afternoon.\nB）Buy books.",
                "Buy",
                "Sell",
            ),
            (
                "The children saw a rabbit beside the garden fence.",
                " a ",
                " ",
            ),
            (
                "That day I went to speak with the village teacher.",
                " I ",
                " ",
            ),
            (
                "One day they arrived at ___ theatre in the village.",
                "___",
                "the",
            ),
            (
                "56. We returned to the station after ____ (we) train had left.",
                "(we)",
                "(he)",
            ),
            (
                "The children met near the garden gate in the afternoon.\nB. Buy books.",
                "Buy",
                "Sell",
            ),
            (
                "The children met near the garden gate in the afternoon.\nB. Buy books.",
                "B.",
                "D.",
            ),
        ] {
            let changed = raw.replace(word, other);
            assert!(!preserves(raw, &changed), "{word}");
            assert!(reconcile(raw, &changed).is_none());
        }
        let wrapped = "The children met near the garden gate in the afternoon.\nB. They decided to\nbuy books together.";
        assert!(!preserves(wrapped, &wrapped.replace("buy", "sell")));
        let first = "The X children walked through the garden beside some tall trees.";
        let rest = "\n22. On the way home they found a bottle in the river.";
        let old = format!("{first}{rest}");
        let expected = old.replace(" X ", " ");
        let unknown = format!("{}\n22. Other text", first.replace(" X ", " "));
        assert_eq!(reconcile(&old, &unknown), Some(expected));
        assert_eq!(reconcile(&old, &unknown.replace("22.", "28.")), None);
        assert_eq!(reconcile(&old, &format!("{unknown}\n{first}")), None);
    }

    #[test]
    fn fs_vision_078_never_copy_a_changed_number_from_a_different_line() {
        let lead = "Every afternoon the teachers waited by the gate for the last bus.";
        let plain = "The happy children X walked through the garden beside the tall trees.";
        let last = "22. At the station they found a bottle beside the railings.";
        let raw = format!("{lead}\n{plain}\n{last}");
        let changed = raw.replace(" X ", " ").replace("22.", "28.");
        let expected = raw.replace(" X ", " ");
        assert_eq!(reconcile(&raw, &changed), Some(expected));
        let other = changed.replace(
            lead,
            "A very different paragraph without the printed anchor.",
        );
        assert_eq!(reconcile(&raw, &other), None);
        assert_eq!(
            reconcile(
                &raw,
                &other.replace(
                    "At the station they found a bottle beside the railings.",
                    "More words."
                )
            ),
            None
        );
        let duplicate = format!("{raw}\n{plain}");
        assert!(reconcile(&duplicate, &changed).is_none());
        assert!(reconcile(&raw, &changed.replace("happy", "sad")).is_none());
        let question = raw.replace("children X", "children cannot");
        assert!(reconcile(&question, &changed).is_none());
        let cues = raw.replace("children X", "children ____ X");
        assert!(reconcile(&cues, &changed.replace("children", "children ____")).is_none());
    }

    #[test]
    fn fs_vision_072_search_render_is_bound_to_the_authorized_snapshot_and_respects_cache_only() {
        use super::super::{erase, provider};
        let tmp = tempfile::tempdir().unwrap();
        let mut page = sheet();
        mark(&mut page);
        let bytes = rgb_png(&page).unwrap();
        let hash = journal::sha(&bytes);
        let mut cfg = provider::ZybConfig {
            enabled: true,
            allow_image_upload: true,
            ..Default::default()
        };
        let calls = std::cell::Cell::new(0);
        let mocked = |_: &provider::ZybConfig, sent: &[u8]| -> Result<Value, String> {
            calls.set(calls.get() + 1);
            assert_ne!(journal::sha(sent), hash);
            let p = photos::decode(sent).unwrap();
            assert_eq!(p.dimensions(), page.dimensions());
            assert!(p[(60, 130)][1] > 185);
            assert!(p[(128, 96)][1] < 75);
            Err("fixture offline".into())
        };
        let mut local = Page::new(&bytes, &hash);
        let result = local
            .read_with(&Default::default(), RAW, |_| Some(CLEAN.into()))
            .unwrap();
        assert_eq!(result["text"], CLEAN);
        assert_eq!(local.search_view().unwrap().1, "本机去笔迹");
        let cache = paper::ReadCache::default();
        let mut uncached = Page::new(&bytes, &hash);
        assert!(
            uncached
                .read_with(&cache, RAW, |_| Some(CLEAN.into()))
                .is_some()
        );
        let mut recovered = Page::new(&bytes, &hash);
        recovered.apply_angle(90);
        let mut reran = false;
        let _ = recovered.read_with(&cache, RAW, |_| {
            reran = true;
            None
        });
        assert!(reran);
        let mut identical = Page::new(&bytes, &hash);
        assert!(
            identical
                .read_with(&Default::default(), RAW, |_| Some(RAW.into()))
                .is_none()
        );
        assert_eq!(identical.search_view().unwrap().0, &page);
        let mut conflict = Page::new(&bytes, &hash);
        assert!(
            conflict
                .read_with(&Default::default(), RAW, |_| Some(
                    CLEAN.replace("21.", "28.")
                ))
                .is_none()
        );
        assert_eq!(conflict.search_view().unwrap().1, "本机明暗调整");
        assert_eq!(conflict.search_view().unwrap().0, &page);
        let run = |cfg: &provider::ZybConfig, h: &str, offline: bool| {
            if h != hash {
                return erase::retry(
                    &Page::new(&bytes, h),
                    cfg,
                    tmp.path(),
                    offline,
                    Some(&mocked),
                );
            }
            erase::retry(&local, cfg, tmp.path(), offline, Some(&mocked))
        };
        assert!(run(&cfg, "stale", false).unwrap().is_none());
        cfg.allow_image_upload = false;
        assert!(run(&cfg, &hash, false).unwrap().is_none());
        cfg.allow_image_upload = true;
        cfg.enabled = false;
        assert!(run(&cfg, &hash, false).unwrap().is_none());
        cfg.enabled = true;
        cfg.authorized_image_sha256 = Some(vec![hash.clone()]);
        assert_eq!(
            run(&cfg, &hash, false).unwrap_err(),
            "ZYB_IMAGE_OUTSIDE_AUTHORIZED_SCOPE"
        );
        cfg.authorized_image_sha256 = None;
        let cold = run(&cfg, &hash, true).unwrap().unwrap();
        assert_eq!(calls.get(), 0);
        assert_eq!(cold["status"], "UNAVAILABLE");
        let online = run(&cfg, &hash, false).unwrap().unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(online["images"][0]["error"], "fixture offline");
        assert_eq!(online["render"], cold["render"]);
        assert_eq!(online["render"]["original_sha256"], hash);
        assert_eq!(
            online["render"]["processed_sha256"],
            online["images"][0]["image_sha256"]
        );
        assert_eq!(journal::sha(&bytes), hash);
        assert!(std::fs::read_dir(tmp.path()).unwrap().flatten().all(|f| {
            !f.path()
                .extension()
                .is_some_and(|ext| ext == "jpg" || ext == "png")
        }));
    }

    #[test]
    fn fs_vision_063_local_separation_cannot_change_option_bodies() {
        use crate::worker::marking::local_choice::SHEET;
        let raw = SHEET.replace("welcomed", "welcamed");
        assert!(preserves(&raw, SHEET));
        for changed in [
            SHEET.replace("Do homework.", ""),
            SHEET.replace("Buy", "Sell"),
            SHEET
                .replace("Find space.", "Buy books.")
                .replace("B. Buy books.", "B. Find space."),
            SHEET.replace("start", "leave"),
        ] {
            assert_ne!(changed, SHEET);
            assert!(!preserves(&raw, &changed), "{changed}");
            let second = "\n5. How did the children leave?\nA. By car.\nB. By boat.\nC. On foot.\nD. By train.";
            assert!(!preserves(
                &format!("{raw}{second}"),
                &format!("{changed}{second}")
            ));
        }
    }

    #[test]
    fn fs_vision_062_second_scale_is_not_the_cached_intake_pass() {
        let page = sheet();
        let data = rgb_png(&page).unwrap();
        let cache = paper::ReadCache::<String>::default();
        assert_eq!(second_scale(&page), 320);
        assert_eq!(second_scale(&RgbImage::new(100, 2550)), 1760);
        assert!(reread_at_scale(&cache, &data, |_, _| Some(String::new())).is_none());
        assert!(reread_at_scale(&cache, &data, |_, _| Some("\u{fffd}".to_owned())).is_none());
        let first = reread_at_scale(&cache, &data, |img, n| {
            assert_eq!(img.dimensions(), page.dimensions());
            assert!(n < img.width());
            Some(CLEAN.into())
        });
        assert_eq!(first.as_deref(), Some(CLEAN));
        assert_eq!(
            reread_at_scale(&cache, &data, |_, _| panic!("second decode")),
            first
        );
        let narrow = rgb_png(&RgbImage::new(36, 390)).unwrap();
        assert!(reread_at_scale(&cache, &narrow, |_, _| panic!("too narrow")).is_none());
    }

    #[test]
    fn fs_vision_059_cache_shares_visual_text_but_not_the_acceptance_decision() {
        let mut page = sheet();
        mark(&mut page);
        let bytes = rgb_png(&page).unwrap();
        let hash = journal::sha(&bytes);
        let cache = paper::ReadCache::default();
        let changed = RAW.replace("22.", "28.");
        let calls = std::cell::Cell::new(0);
        let read = |response: Option<&str>, old: &str| {
            with_cache(&cache, &bytes, &hash, old, |_| {
                calls.set(calls.get() + 1);
                response.map(String::from)
            })
        };
        assert!(read(None, RAW).is_none());
        assert!(read(Some("   "), RAW).is_none());
        assert!(read(Some(CLEAN), &changed).is_none());
        assert_eq!(calls.get(), 3);
        let accepted = read(None, RAW).unwrap();
        assert_eq!(accepted["text"], CLEAN);
        assert!(read(None, &changed).is_none());
        assert!(read(None, CLEAN).is_none());
        assert!(read(None, "").is_none());
        assert_eq!(calls.get(), 3);
        page.put_pixel(1, 1, Rgb([53; 3]));
        let other = rgb_png(&page).unwrap();
        assert!(with_cache(&cache, &other, &hash, RAW, |_| panic!("stale")).is_none());
        let v = with_cache(&cache, &other, &journal::sha(&other), RAW, |_| {
            Some(CLEAN.into())
        })
        .unwrap();
        assert_ne!(accepted["original_sha256"], v["original_sha256"]);
    }

    #[test]
    fn fs_vision_051_local_print_separates_ink_before_ocr() {
        let mut page = sheet();
        mark(&mut page);
        let bytes = rgb_png(&page).unwrap();
        let hash = journal::sha(&bytes);
        let layer = from_bytes(&bytes, &hash, RAW, |print| {
            assert!(print[(60, 130)][1] > 200);
            assert_eq!(print[(128, 96)], Rgb([24; 3]));
            Some(CLEAN.into())
        })
        .unwrap();
        assert_eq!(layer["reader"], "本地印刷层");
        assert_eq!(layer["text"], CLEAN);
        assert_eq!(layer["original_sha256"], hash);
        assert_eq!(layer["ink_colour"], "红");
        assert!(layer.get("processed_path").is_none());
        assert!(from_bytes(&bytes, &hash, RAW, |_| None).is_none());
        assert!(from_bytes(&bytes, "wrong", RAW, |_| panic!()).is_none());
        let broken = &bytes[..12];
        assert!(from_bytes(broken, &journal::sha(broken), RAW, |_| panic!()).is_none());

        let mut long = RgbImage::from_pixel(400, 3201, Rgb([248; 3]));
        image::imageops::replace(&mut long, &page, 0, 0);
        let mut blank = RgbImage::from_pixel(400, 300, Rgb([248; 3]));
        mark(&mut blank);
        let mut block = sheet();
        for y in 100..170 {
            for x in 30..100 {
                block.put_pixel(x, y, Rgb([210, 25, 35]));
            }
        }
        for rejected in [sheet(), blank, block, long] {
            let data = rgb_png(&rejected).unwrap();
            assert!(from_bytes(&data, &journal::sha(&data), RAW, |_| panic!()).is_none());
        }
    }

    #[test]
    fn fs_vision_052_local_print_preserves_numbers_and_english() {
        assert!(preserves(RAW, CLEAN));
        assert!(!preserves("", CLEAN));
        assert!(!preserves("21. X Yes", "21. Yes"));
        assert!(!preserves(&format!("{RAW} 22"), CLEAN));
        assert!(!preserves(&RAW.replace("they", "they NOT"), CLEAN));
        assert!(!preserves(
            &format!("{RAW} A. Yes"),
            &format!("{CLEAN} Yes")
        ));
        let long = CLEAN.repeat(10);
        assert!(!preserves(&long, &format!("{long} {}", "qwzx".repeat(12))));
        for bad in [
            String::new(),
            RAW.replace(' ', "\n"),
            CLEAN.replace("22.", ""),
            CLEAN.replace("22.", "23."),
            CLEAN.replace("21.", "22.").replace("22. What", "21. What"),
            CLEAN.replace("children walked through", "through walked children"),
            CLEAN.replace("children walked", "students looked"),
            format!("{CLEAN} %#!@?%#!@?"),
            format!("{CLEAN} x y z q j k"),
            format!("{CLEAN} qwxzqwxzqwxzqwxz"),
            format!("{CLEAN} \u{fffd}"),
        ] {
            assert!(!preserves(RAW, &bad), "{bad:?}");
        }
    }
}
