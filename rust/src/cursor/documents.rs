//! Recover a student file card from WeCom's downloaded copy before forming the question.
use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::UNIX_EPOCH,
};
const MISSING: &str = "程序没拿到文件内容";
const EXTENSIONS: &str = "docx?|pdf|txt|rtf|wps|xlsx?|pptx?|md";
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn ext(p: &Path) -> String {
    p.extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_lowercase()
}
pub fn find(root: &Path, info: &Value, seen: f64) -> Option<PathBuf> {
    let name = Path::new(s(info, "name"));
    let suffix = ext(name);
    let size = info["size"].as_f64()?;
    let tolerance = (size * 0.06).max(512.);
    let mut names = info["spellings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if names.is_empty() {
        names.push(s(info, "name"))
    }
    let patterns = names
        .iter()
        .filter_map(|n| {
            let stem = Path::new(n).file_stem()?.to_str()?;
            Regex::new(&format!(
                r"(?i)\A{}(?:\(\d+\))?\z",
                regex::escape(stem).replace('…', ".*")
            ))
            .ok()
        })
        .collect::<Vec<_>>();
    let months = [-40, -1, 0, 1]
        .iter()
        .filter_map(|day| {
            Local
                .timestamp_opt(seen.floor() as i64 + day * 86400, 0)
                .single()
        })
        .map(|d| d.format("%Y-%m").to_string())
        .collect::<BTreeSet<_>>();
    let mut best: Option<(f64, PathBuf)> = None;
    for account in fs::read_dir(root).ok()?.flatten() {
        for month in &months {
            let Ok(files) = fs::read_dir(account.path().join("Cache").join("File").join(month))
            else {
                continue;
            };
            for file in files.flatten() {
                let p = file.path();
                if ext(&p) != suffix
                    || !p
                        .file_stem()
                        .and_then(|x| x.to_str())
                        .is_some_and(|v| patterns.iter().any(|re| re.is_match(v)))
                {
                    continue;
                }
                let Ok(meta) = file.metadata() else { continue };
                let Some(mtime) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                else {
                    continue;
                };
                if meta.is_file()
                    && (meta.len() as f64 - size).abs() <= tolerance
                    && mtime <= seen + 600.
                    && best.as_ref().is_none_or(|v| v.0 < mtime)
                {
                    best = Some((mtime, p))
                }
            }
        }
    }
    best.map(|v| v.1)
}
fn io(e: std::io::Error) -> &'static str {
    match e.kind() {
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::NotFound => "FileNotFoundError",
        _ => "OSError",
    }
}
fn word(p: &Path) -> Result<String, &'static str> {
    let mut zip = zip::ZipArchive::new(File::open(p).map_err(io)?).map_err(|_| "BadZipFile")?;
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .map_err(|_| "KeyError")?
        .read_to_string(&mut xml)
        .map_err(io)?;
    let doc = roxmltree::Document::parse(&xml).map_err(|_| "ParseError")?;
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let mut lines = Vec::new();
    for p in doc.descendants().filter(|v| v.has_tag_name((ns, "p"))) {
        let mut str = String::new();
        for n in p
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().namespace() == Some(ns))
        {
            match n.tag_name().name() {
                "t" => str.push_str(n.text().unwrap_or_default()),
                "tab" => str.push('\t'),
                "br" => str.push('\n'),
                _ => (),
            }
        }
        if !str.trim().is_empty() {
            lines.push(str.trim_end().to_owned())
        }
    }
    Ok(lines.join("\n"))
}
pub fn read(p: &Path) -> Result<String, &'static str> {
    let body = match ext(p).as_str() {
        "docx" => word(p)?,
        "pdf" => {
            let doc = lopdf::Document::load(p).map_err(|_| "PdfReadError")?;
            let mut pages = vec![];
            for index in doc.get_pages().keys().take(20) {
                let t = doc.extract_text(&[*index]).map_err(|_| "PdfReadError")?;
                pages.push(t.trim().to_owned())
            }
            pages.join("\n")
        }
        "txt" | "md" => {
            let mut raw = vec![];
            File::open(p)
                .map_err(io)?
                .take(400000)
                .read_to_end(&mut raw)
                .map_err(io)?;
            if let Ok(v) = std::str::from_utf8(raw.strip_prefix(&[239, 187, 191]).unwrap_or(&raw)) {
                v.to_owned()
            } else {
                encoding_rs::GB18030
                    .decode_without_bom_handling_and_without_replacement(&raw)
                    .unwrap_or_else(|| String::from_utf8_lossy(&raw))
                    .into_owned()
            }
        }
        _ => String::new(),
    };
    Ok(body.trim().to_owned())
}
pub fn message_text(info: &Value, root: &Path, seen: f64) -> String {
    let (name, label) = (s(info, "name"), s(info, "label"));
    let pre = format!("（学生发来了文件《{name}》，{label}");
    if !matches!(ext(Path::new(name)).as_str(), "docx" | "pdf" | "txt" | "md") {
        return format!("{pre}；这种文件程序读不了内容，请学生把内容直接发文字或拍照）");
    }
    let Some(path) = find(root, info, seen) else {
        return format!("{pre}，{MISSING}）");
    };
    match read(&path) {
        Err(e) => format!("{pre}，{MISSING}：{e}）"),
        Ok(t) if t.is_empty() => {
            format!("{pre}，文件里没有读出文字，可能是扫描件或图片，请学生直接拍照发来）")
        }
        Ok(t) => {
            let mut out = format!("（学生发来的文件《{name}》的全文）\n");
            if let Some((i, _)) = t.char_indices().nth(12000) {
                out.push_str(&t[..i]);
                out.push_str("\n……（文件较长，后面没有收进来）")
            } else {
                out.push_str(&t)
            }
            out
        }
    }
}
pub fn unresolved(text: &str) -> Option<(String, String)> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^（学生发来了文件《(.+?)》，(.+?)，程序没拿到文件内容(?:：\w+)?）$").unwrap()
    });
    let m = RE.captures(text)?;
    Some((m[1].into(), m[2].into()))
}

/// Through v6 the first extension ended the name, even in a.doc.docx.
/// Return only a read-boundary key, never a spelling usable for file lookup.
#[cfg(all(windows, feature = "native-ocr"))]
pub(super) fn previous_card_fingerprint(text: &str) -> Option<String> {
    static FIRST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)^([^/\\:*?"<>|\[\]\n]{{1,120}}?\.(?:{EXTENSIONS}))(?:[^a-z]|$)"#
        ))
        .unwrap()
    });
    let old = parse_card(text, &FIRST)?;
    Some(super::fingerprint::text_key(&format!(
        "{}\n{}",
        s(&old, "name"),
        s(&old, "label")
    )))
}

pub fn card(text: &str) -> Option<Value> {
    // A Word/Excel icon can be a separate OCR token on the filename line.
    // Require the final extension so neither a.doc.docx nor a.pdf.tmp aliases a shorter file.
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)^([^/\\:*?"<>|\[\]\n]{{1,120}}\.(?:{EXTENSIONS}))(?:\s+(?:W|X|P|PDF|TXT))?$"#
        ))
        .unwrap()
    });
    parse_card(text, &NAME)
}

fn parse_card(text: &str, filename: &Regex) -> Option<Value> {
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(\d+(?:\.\d+)?)\s*([KMG]B?|B|字节)$").unwrap());
    static ICON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]{1,4}\s+").unwrap());
    let cleaned = text.replace("[表情]", "");
    let lines: Vec<_> = cleaned
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !(2..=4).contains(&lines.len()) {
        return None;
    }
    let mut sizes = vec![];
    let mut names = vec![];
    for line in lines {
        if let Some(m) = SIZE.captures(line) {
            sizes.push(m);
        } else if let Some(m) = filename.captures(line) {
            names.push(m[1].trim().to_string());
        }
    }
    if sizes.len() != 1 || names.len() != 1 {
        return None;
    }
    let raw = &names[0];
    let short = ICON.replace(raw, "");
    let m = &sizes[0];
    let unit = match &m[2].to_ascii_uppercase()[..] {
        "K" | "KB" => 1024.,
        "M" | "MB" => 1048576.,
        "G" | "GB" => 1073741824.,
        _ => 1.,
    };
    let spellings = if short == *raw {
        vec![raw.as_str()]
    } else {
        vec![short.as_ref(), raw.as_str()]
    };
    Some(
        serde_json::json!({"name":short,"label":format!("{}{}",&m[1],&m[2]),"size":m[1].parse::<f64>().ok()?*unit,"spellings":spellings}),
    )
}
