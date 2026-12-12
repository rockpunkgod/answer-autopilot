use super::{Material, Result, roles, s};
use crate::config::Settings;
use crate::cursor::fingerprint;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

fn letters(text: &str) -> String {
    text.nfkc()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect()
}

fn echo(body: &str, length: usize, photo: &str) -> bool {
    let page = letters(photo);
    // A student can paste the English passage and append a short Chinese question.
    // The English alone must not outweigh words that are absent from the picture.
    if body
        .split(|c: char| c.is_ascii())
        .any(|part| part.chars().nth(1).is_some() && !page.contains(part))
    {
        return false;
    }
    // Measure coverage of the bubble: it can be a small excerpt of a whole page.
    // Ordered runs tolerate scattered OCR substitutions. Common short words alone do not count.
    let covered: usize = fingerprint::matching_block_sizes(body, &page, false)
        .into_iter()
        .filter(|&n| n >= 6)
        .sum();
    covered * 5 >= length * 4
}

#[derive(Default)]
pub(super) struct Attribution {
    pub reasons: BTreeMap<usize, &'static str>,
    pub photos: BTreeMap<usize, Result<(String, Option<String>)>>,
}

impl Attribution {
    // Inspect against the group's names before the normal full-label registration pass.
    pub fn inspect(
        db: &Connection,
        group: &str,
        settings: &Settings,
        view: &[Value],
        skip: usize,
        first_student: usize,
        material: &mut impl Material,
    ) -> Result<Self> {
        let mut found = Self::default();
        for (i, row) in view.iter().enumerate().skip(skip) {
            let name = s(row, "sender");
            if row["side"] != "left" || name.is_empty() {
                continue;
            }
            let sentence = roles::sentence_label(name);
            let start = i.saturating_sub(2).max(first_student);
            let end = (i + 3).min(view.len());
            let mut images = (start..end)
                .filter(|&j| view[j]["kind"] == "image" && view[j]["side"] == "left")
                .peekable();
            let possible_echo = row["kind"] == "text" && images.peek().is_some();
            if !sentence && !possible_echo {
                continue;
            }
            if !roles::resolve_sender(db, group, name, row["sender_cut"] == true, false)?.is_empty()
            {
                continue;
            }
            if sentence {
                found.reasons.insert(i, "昵称行疑似正文");
                continue;
            }
            let body = letters(s(row, "text"));
            let length = body.chars().count();
            if length < 48 {
                continue;
            }
            for index in images {
                let neighbor = &view[index];
                let author = s(neighbor, "sender");
                if author.is_empty()
                    || neighbor["sender_cut"] == true
                    || row["sender_cut"] == true
                    || fingerprint::norm_name(author) == fingerprint::norm_name(name)
                    || roles::is_staff(settings, author)
                {
                    continue;
                }
                let known = roles::resolve_sender(db, group, author, false, false)?;
                if roles::is_staff(settings, &known) {
                    continue;
                }
                // Preserve the original result for ingestion, including a failed read.
                let photo = found
                    .photos
                    .entry(index)
                    .or_insert_with(|| material.photo(db, index));
                if let Ok((page, _)) = photo
                    && echo(&body, length, page)
                {
                    found.reasons.insert(i, "文字与相邻图片的识别内容高度重合");
                    break;
                }
            }
        }
        Ok(found)
    }
}
