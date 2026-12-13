//! Read a split A–G passage only from the column physically between its heading and option A.
use crate::{
    detector::PageOcr,
    paper,
    photos::{self, PhotoResult},
    reading_passages,
};
use image::imageops::crop_imm;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{LazyLock, Mutex},
};

static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"七选五|选项中有两项为多余选项|第二节\s*[（(]\s*共\s*5\s*小题").unwrap()
});
static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z]+").unwrap());
static ENGLISH: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z]{2,}").unwrap());
type Key = (photos::PhotoDigest, String);
static CACHE: LazyLock<Mutex<VecDeque<(Key, String)>>> = LazyLock::new(Mutex::default);

fn words(text: &str) -> Vec<String> {
    WORDS
        .find_iter(&text.to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect()
}
fn read(ocr: &mut PageOcr, bytes: &[u8], first: &str) -> PhotoResult<String> {
    let page = photos::decode(bytes)?;
    let (_, page) = ocr.upright(&page)?;
    let page = photos::lanczos_thumbnail(&page, 2200);
    let rows = ocr.rows(&page, true, false)?;
    let mut expected = vec!["a".to_string()];
    expected.extend(words(first));
    let matched = rows
        .iter()
        .filter(|(_, t, _)| words(t) == expected)
        .map(|r| r.0)
        .collect::<Vec<_>>();
    let [label] = matched.as_slice() else {
        return Ok(String::new());
    };
    let Some(heading) = rows
        .iter()
        .filter(|(b, t, _)| b[3] <= label[1] && HEADING.is_match(t))
        .max_by_key(|(b, _, _)| b[1])
        .map(|r| r.0)
    else {
        return Ok(String::new());
    };
    let (mut left, mut right) = (0, page.width() as i32);
    if let Some(x) = reading_passages::gutter(&rows, right) {
        if heading[2].max(label[2]) <= x {
            right = x
        } else if heading[0].min(label[0]) >= x {
            left = x
        } else {
            return Ok(String::new());
        }
    }
    let (top, bottom) = (heading[3].max(0), label[1].min(page.height() as i32));
    if left >= right || top >= bottom {
        return Ok(String::new());
    }
    let part = crop_imm(
        &page,
        left as u32,
        top as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    )
    .to_image();
    let lines = ocr.rows(&part, true, true)?;
    let kept = lines
        .iter()
        .filter(|(_, t, _)| {
            ENGLISH.is_match(t) || !t.trim().is_empty() && t.trim().chars().all(char::is_numeric)
        })
        .collect::<Vec<_>>();
    Ok(paper::lines(&kept)
        .into_iter()
        .map(|v| v.1)
        .collect::<Vec<_>>()
        .join("\n"))
}
pub fn split_gap_passage(ocr: &mut PageOcr, photo: &Value, first_option: &str) -> String {
    let Some(p) = photo["image_path"].as_str().filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let path = Path::new(p);
    let result = (|| -> PhotoResult<String> {
        let (digest, bytes) = photos::snapshot(path)?;
        let key = (digest, first_option.to_owned());
        if let Ok(mut cache) = CACHE.lock()
            && let Some(i) = cache.iter().position(|v| v.0 == key)
        {
            let hit = cache.remove(i).unwrap();
            let answer = hit.1.clone();
            cache.push_back(hit);
            return Ok(answer);
        }
        let text = read(ocr, &bytes, first_option)?;
        if let Ok(mut cache) = CACHE.lock() {
            cache.push_back((key, text.clone()));
            if cache.len() > 48 {
                cache.pop_front();
            }
        }
        Ok(text)
    })();
    result.unwrap_or_else(|e| {
        eprintln!(
            "七选五原图局部重读失败，保留原题面（图片 {}）：{e}",
            photo["id"]
        );
        String::new()
    })
}
