//! 彩笔分离后的本地卷面复读。只提供补充文本，黑色手写仍可能保留。
use super::super::journal;
use answer_vision::{desk, detector::PageOcr, ink, paper, photos};
use image::{GrayImage, ImageReader, RgbImage};
use regex::Regex;
use serde_json::{Value, json};
use std::{io::Cursor, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

#[path = "../../../../shared/sequence.rs"]
mod sequence;
use sequence::Matcher;

const SIDE: u32 = 2200;

pub(super) fn reread(ocr: &mut PageOcr, bytes: &[u8], hash: &str, original: &str) -> Option<Value> {
    static PRINT: LazyLock<paper::ReadCache<Value>> = LazyLock::new(Default::default);
    with_cache(&PRINT, bytes, hash, original, |page| {
        paper::photo_text(ocr, page, SIDE).ok()
    })
}

fn with_cache(
    cache: &paper::ReadCache<Value>,
    bytes: &[u8],
    hash: &str,
    original: &str,
    read: impl FnOnce(&RgbImage) -> Option<String>,
) -> Option<Value> {
    if original.trim().is_empty() || journal::sha(bytes) != hash {
        return None;
    }
    // Cache the independent visual reading, never a decision about a
    // specific transcript. A corrected original can change the verdict.
    let layer = cache
        .read(bytes, |snapshot| Ok(extract(snapshot, hash, read)))
        .ok()??;
    preserves(original, layer["text"].as_str()?).then_some(layer)
}

fn extract(
    bytes: &[u8],
    hash: &str,
    read: impl FnOnce(&RgbImage) -> Option<String>,
) -> Option<Value> {
    // 与 photos::load 共用解码和 EXIF 校正，尺寸、哈希和复读绑定同一份字节。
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
    let page = photos::thumbnail(&photos::decode(bytes).ok()?, SIDE);
    let detected = ink::detect(&page).ok()?;
    if detected.colour.is_empty() {
        return None;
    }
    let boxes = ink::red_marks(&detected.mask).ok()?;
    if boxes.is_empty() || (detected.colour == "红" && desk::barrel(&detected.mask, &boxes).ok()?)
    {
        return None;
    }

    // 只修补 red_marks 接受的内框。跳过贴边杂物，遇到跨页线条或实色块则放弃。
    let (w, h) = page.dimensions();
    let mut mask = GrayImage::new(w, h);
    for &[x, y, r, b] in &boxes {
        let (width, height) = ((r - x) as u32, (b - y) as u32);
        if width > w / 2 || height > h / 2 {
            return None;
        }
        let mut count = 0;
        for yy in y..b {
            for xx in x..r {
                let pos = (xx as u32, yy as u32);
                mask[pos] = detected.mask[pos];
                count += u32::from(mask[pos][0] != 0);
            }
        }
        if count * 2 > width * height {
            return None;
        }
    }
    let before = coloured(&page, &mask);
    if before < 30 || before * 25 > mask.as_raw().len() {
        return None;
    }
    let print = ink::print_layer(&page, &mask).ok()?;
    // 至少去掉四分之三的强色像素，且卷面仍有深色字迹。
    let dark = print
        .pixels()
        .filter(|p| p.0.iter().all(|&v| v < 150))
        .take(100)
        .count();
    if dark < 100 || coloured(&print, &mask) * 4 > before {
        return None;
    }
    let text = read(&print)?;
    let text = text.trim();
    (!text.is_empty() && !text.contains('\u{fffd}')).then(|| {
        json!({
            "reader": "本地印刷层", "text": text, "original_sha256": hash,
            "ink_colour": detected.colour, "mark_count": boxes.len()
        })
    })
}

fn coloured(page: &RgbImage, mask: &GrayImage) -> usize {
    mask.pixels()
        .zip(page.pixels())
        .filter(|(m, p)| {
            let [r, g, b] = p.0;
            m[0] != 0 && r.max(g).max(b) - r.min(g).min(b) >= 32
        })
        .count()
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

fn preserves(original: &str, text: &str) -> bool {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z]{2,}").unwrap());
    let normalize = |s: &str| s.nfkc().collect::<String>().to_ascii_lowercase();
    let old = normalize(original);
    let new = normalize(text);
    // 保留行内题号、选项标识和否定词的顺序与重复次数，短词丢失会改变题意。
    fn anchors(s: &str) -> impl Iterator<Item = &str> {
        static ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"[0-9]+|\b[a-g][.、)]|\b(?:no|not|never|except|least|false|incorrect)\b|n['’]t\b",
            )
            .unwrap()
        });
        ANCHOR.find_iter(s).map(|m| m.as_str())
    }
    if old == new
        || new.trim().is_empty()
        || new.contains('\u{fffd}')
        || !anchors(&old).eq(anchors(&new))
        || !options_unchanged(original, text)
    {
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
