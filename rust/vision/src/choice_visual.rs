//! Bind each printed figure, blank and cross-page reference to the question on its original page.
use crate::{
    checked_papers::{rows, text},
    detector::{PageOcr, Row},
    grade_read::Ask,
    photo_url,
    photos::{self, PhotoResult},
};
use image::{RgbImage, imageops::crop_imm};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

macro_rules! pattern {
    ($name:ident,$s:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
    };
}
mod blanks;
mod figures;
pattern!(NUMBER, r"(?m)^\s*(\d{1,3})\s*[.．、)]\s*");
pattern!(OPTION, r"[（(]\s*([ABCD])\s*[)）]|([ABCD])[.．、)]\s*");
pattern!(
    HEADING,
    r"第\s*(\d+)\s*[至到]\s*(\d+)\s*[題题]\s*[为為]\s*[題题][組组]"
);
pattern!(PASSAGE, r"(?:[A-Za-z]+[ ,]+){4}[A-Za-z]+");
pattern!(
    PICTURE,
    r"(?i)\b(?:which|what)\b[^?\n]{0,100}\b(?:pictures?|diagrams?|illustrations?|drawings?|graphs?|maps?)\b"
);
pattern!(
    REFERENCE,
    r"(?i)\b(?:shown|marked|located|labelled|labeled|indicated)\b[^.?]{0,40}\b(?:map|diagram|figure|graph|picture)\b"
);
pattern!(ROUTE, r"(?i)\b(?:route|journey|itinerary|path)\b");
pattern!(
    ASK_HAND,
    r"(?i)\b(?:which hand|left.hand|right.hand|handed)\b"
);
pattern!(HAS_BLANK, r"[（(]A[)）]");
pattern!(UNIT, r"^\s*([（(]?)([ABCD])([)）.．])\s*$");
pub type Pages = Vec<(i64, Vec<u32>)>;
pub struct FigureConfig {
    pub data_dir: PathBuf,
    pub u2_model: String,
    pub u2_enabled: bool,
    pub u2_timeout: Duration,
}
fn options(t: &str) -> Vec<(char, usize, usize)> {
    OPTION
        .captures_iter(t)
        .filter_map(|c| {
            let hit = c.get(0)?;
            if c.get(1).is_none()
                && t[..hit.start()]
                    .chars()
                    .next_back()
                    .is_some_and(|x| !x.is_whitespace())
            {
                return None;
            }
            Some((
                c.get(1).or_else(|| c.get(2))?.as_str().chars().next()?,
                hit.start(),
                hit.end(),
            ))
        })
        .collect()
}
pub fn blocks(t: &str) -> Vec<(u32, &str)> {
    let numbers = NUMBER.captures_iter(t).collect::<Vec<_>>();
    let mut out: Vec<(u32, &str)> = vec![];
    for (i, c) in numbers.iter().enumerate() {
        let block = &t[c.get(0).unwrap().end()
            ..numbers
                .get(i + 1)
                .map_or(t.len(), |x| x.get(0).unwrap().start())];
        if options(block).is_empty() {
            continue;
        }
        let Ok(n) = c[1].parse() else { continue };
        if let Some(v) = out.iter_mut().find(|(old, _)| *old == n) {
            v.1 = ""
        } else {
            out.push((n, block))
        }
    }
    out
}
fn stems(t: &str) -> BTreeMap<u32, String> {
    blocks(t)
        .into_iter()
        .filter_map(|(n, t)| {
            Some((
                n,
                t[..options(t).first()?.1]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            ))
        })
        .collect()
}
fn key(t: &str) -> String {
    t.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}
pub fn scope_reading_pages(catalog: &[Value], task: &mut Value, wanted: &BTreeSet<u32>) {
    if task["type"] != "阅读理解" || wanted.is_empty() {
        return;
    }
    let mut covered = BTreeSet::new();
    let mut neighbours = vec![];
    for p in catalog {
        let t = text(&p["text"]);
        let n = &p["image_number"];
        if !rows(&task["images"]).contains(n) {
            continue;
        }
        let matches = HEADING.captures_iter(t).collect::<Vec<_>>();
        let [h] = matches.as_slice() else { continue };
        if PASSAGE.is_match(&t[..h.get(0).unwrap().start()]) {
            continue;
        }
        let (Ok(first), Ok(last)) = (h[1].parse::<u32>(), h[2].parse::<u32>()) else {
            continue;
        };
        if last < first || last > 999 {
            continue;
        }
        let printed = blocks(t)
            .into_iter()
            .map(|(n, _)| n)
            .collect::<BTreeSet<_>>();
        if printed != (first..=last).collect() {
            continue;
        }
        covered.extend(wanted.intersection(&printed).copied());
        if wanted.is_disjoint(&printed) {
            neighbours.push(n)
        }
    }
    if *wanted == covered
        && !neighbours.is_empty()
        && let Some(v) = task["images"].as_array_mut()
    {
        v.retain(|n| !neighbours.contains(&n));
    }
}
pub fn original_pages_available(writing: bool, base: &str, model: &str, probe: &Value) -> bool {
    writing
        && matches!(
            base.trim_end_matches('/'),
            "https://api.deepseek.com" | "https://api.deepseek.com/v1"
        )
        && probe["available"] == true
        && probe["model"] == model
        && probe["base_url"] == base
}
fn upright(ocr: &mut PageOcr, path: &Path) -> PhotoResult<RgbImage> {
    let im = photos::load(path)?;
    Ok(ocr.upright(&im)?.1)
}
/// About the most pixels the model keeps of one picture; a larger one is scaled down to this.
const KEPT_PIXELS: f64 = 1_700_000.;
/// How far each part of a page reaches into its neighbours, as a share of one part.
const PART_OVERLAP: f64 = 0.14;

/// Where a page is cut into `count` parts along its longer side, each `[left, top, right, bottom)`.
/// Neighbours overlap, so a question on a cut is whole in one of them. Cutting along the longer
/// side keeps the parts near square, which is what leaves room to enlarge them; a wide photo is
/// cut left to right even though that runs across its lines, and the answers beside the
/// question numbers still fall whole into one part. Where the answers stand at the end of a
/// long line they do not, and the caller asks for `whole_lines`: bands from top to bottom.
fn part_boxes(width: u32, height: u32, count: u32, whole_lines: bool) -> Vec<[u32; 4]> {
    let across = !whole_lines && wide(width, height);
    let length = f64::from(if across { width } else { height });
    (0..count.max(1))
        .map(|i| {
            let share = |edge: f64| (length * edge / f64::from(count.max(1))).round();
            let from = share(f64::from(i) - PART_OVERLAP / 2.).max(0.) as u32;
            let to = share(f64::from(i + 1) + PART_OVERLAP / 2.).min(length) as u32;
            if across { [from, 0, to, height] } else { [0, from, width, to] }
        })
        .collect()
}

/// A page so much wider than tall that its parts are cut across its lines.
fn wide(width: u32, height: u32) -> bool {
    f64::from(width) > 1.25 * f64::from(height)
}

/// The upright page as `count` enlarged parts for the model to read one at a time. Of a whole
/// page it keeps so few pixels that a tick the size of a letter is read as a slash; a part
/// enlarged to what it keeps of one picture shows the same mark about half again as large.
/// With the parts comes whether they were cut across the lines of print.
pub fn page_parts(ocr: &mut PageOcr, path: &Path, count: u32, whole_lines: bool) -> PhotoResult<(Vec<Value>, bool)> {
    let page = upright(ocr, path)?;
    let across = !whole_lines && wide(page.width(), page.height());
    let parts = part_boxes(page.width(), page.height(), count, whole_lines)
        .into_iter()
        .map(|[left, top, right, bottom]| {
            let part = crop_imm(&page, left, top, right - left, bottom - top).to_image();
            let scale = (KEPT_PIXELS / (f64::from(part.width()) * f64::from(part.height())))
                .sqrt()
                .clamp(1., 3.);
            if scale < 1.02 {
                return photo_url::image_part(&part, 2200);
            }
            let size = |side: u32| (f64::from(side) * scale).round() as u32;
            let part = image::imageops::resize(
                &part,
                size(part.width()),
                size(part.height()),
                image::imageops::FilterType::Lanczos3,
            );
            photo_url::image_part(&part, 2200)
        })
        .collect::<PhotoResult<Vec<Value>>>()?;
    Ok((parts, across))
}
pub fn quadrants(page: &RgbImage, n: u32, rows: &[Row]) -> Vec<RgbImage> {
    let num = |t: &str| {
        NUMBER
            .captures(t)
            .filter(|m| m.get(0).unwrap().start() == 0)
            .and_then(|c| c[1].parse::<u32>().ok())
    };
    let starts = rows
        .iter()
        .filter(|(_, t, _)| num(t) == Some(n))
        .map(|r| r.0)
        .collect::<Vec<_>>();
    let [stem] = starts.as_slice() else {
        return vec![];
    };
    let bottom = rows
        .iter()
        .filter(|(b, t, _)| b[1] > stem[3] && num(t).is_some())
        .map(|r| r.0[1])
        .min()
        .unwrap_or(page.height() as i32);
    let mut groups: BTreeMap<(bool, bool), [Vec<[i32; 4]>; 4]> = BTreeMap::new();
    for (b, t, _) in rows {
        if stem[3] <= b[1]
            && b[1] < bottom
            && let Some(c) = UNIT.captures(t)
        {
            let k = (c[2].as_bytes()[0] - b'A') as usize;
            groups
                .entry((!c[1].is_empty(), matches!(&c[3], "." | "．")))
                .or_default()[k]
                .push(*b);
        }
    }
    let grids = groups
        .values()
        .filter(|v| v.iter().all(|x| x.len() == 1))
        .collect::<Vec<_>>();
    let [grid] = grids.as_slice() else {
        return vec![];
    };
    let [a, b, c, d] = std::array::from_fn(|i| grid[i][0]);
    let h = [a, b, c, d].iter().map(|x| x[3] - x[1]).max().unwrap();
    if [
        (a[1] - b[1]).abs(),
        (c[1] - d[1]).abs(),
        (a[0] - c[0]).abs(),
        (b[0] - d[0]).abs(),
    ]
    .into_iter()
    .max()
    .unwrap()
        > h
        || (b[0] - a[0]).min(c[1] - a[1]) < 3 * h
    {
        return vec![];
    }
    let x = b[0].min(d[0]) - h / 4;
    let y = c[1].min(d[1]) - h / 4;
    let right = (x + b[0] - a[0]).min(page.width() as i32);
    let lower = (y + c[1] - a[1]).min(bottom);
    [a, b, c, d]
        .into_iter()
        .enumerate()
        .map(|(i, q)| {
            let l = (q[0] - h / 4).max(0);
            let t = (q[1] - h / 4).max(0);
            crop_imm(
                page,
                l as u32,
                t as u32,
                (if i % 2 == 0 { x } else { right } - l).max(0) as u32,
                (if i < 2 { y } else { lower } - t).max(0) as u32,
            )
            .to_image()
        })
        .collect()
}
pub fn page_content(
    ocr: &mut PageOcr,
    payload: &Value,
    pages: &Pages,
    body: &str,
    kind: &str,
    reading_figures: Option<&Pages>,
) -> PhotoResult<Option<Value>> {
    let gap = kind == "七选五";
    let blank = matches!(kind, "语法填空" | "完形填空");
    let marks = kind == "批改";
    let mut content = vec![json!({"type":"text","text":body})];
    for (n, qs) in pages {
        let Some(p) = rows(&payload["image_catalog"])
            .iter()
            .find(|p| p["image_number"] == *n)
        else {
            return Err("原图不在卷面目录".into());
        };
        let label = qs
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("、");
        let caption = if gap {
            let scope = if label.is_empty() {
                "本篇".into()
            } else {
                format!("第{label}空")
            };
            format!(
                "原图{n}，用于核对{scope}。按印刷空号、栏目和前后句的位置核对，从本篇 A–G 中找选项；区分手写作答、批改和印刷文字，缺页时结合其他已附页。"
            )
        } else if marks {
            if label.is_empty() { format!("原图{n}。") } else { format!("原图{n}。读第{label}题旁的手写字母。") }
        } else if blank {
            let scope = if label.is_empty() { "本篇各空".into() } else { format!("第{label}空") };
            let rows = if kind == "完形填空" { "空号和 A–D 选项表" } else { "空号和括号里的提示词" };
            format!(
                "原图{n}，用于{kind}{scope}。题面以原图印刷的句子、{rows}为准。横线上和空格里的手写字是学生填的，红笔字是批改，都不是印刷内容；上面的识别文字可能把手写字混进了句子，或读错提示词，与原图不一致时看原图。空号被手写字盖住时，按全篇各空的先后顺序数出题号。"
            )
        } else if reading_figures.is_some() {
            format!(
                "原图{n}，用于阅读第{label}题。按题干和印刷位置核对 A–D，把题页和同篇原文对上；同页其他文章、手写圈画与批改分别辨认。"
            )
        } else {
            format!(
                "原图{n}，用于第{label}题。按印刷题号和 A–D 字母定位，直接核对图形、图中文字和选项对应关系。"
            )
        };
        let image = upright(ocr, Path::new(text(&p["image_path"])))
            .and_then(|im| Ok((photo_url::image_part(&im, 2200)?, im)));
        let (part, page) = match image {
            Ok(v) => v,
            Err(e) if gap || blank || marks || reading_figures.is_some() => {
                eprintln!("第 {n} 张题面原图未能读取：{e}");
                content.push(json!({"type":"text","text":format!("原图{n}未能附上，请结合该页已有的印刷片段。")}));
                continue;
            }
            Err(e) => return Err(e),
        };
        content.extend([json!({"type":"text","text":caption}), part]);
        let figures = reading_figures.map_or(qs.as_slice(), |p| {
            p.iter()
                .find(|(k, _)| k == n)
                .map_or(&[], |v| v.1.as_slice())
        });
        if gap || blank || marks || figures.is_empty() {
            continue;
        }
        let page = photos::thumbnail(&page, 2200);
        let parts = (|| -> PhotoResult<()> {
            let lines = ocr.rows(&page, true, true)?;
            for num in figures {
                for (letter, tile) in "ABCD".chars().zip(quadrants(&page, *num, &lines)) {
                    content.extend([json!({"type":"text","text":format!("原图{n}第{num}题，印刷选项 {letter} 的局部。")}),photo_url::image_part(&tile,2200)?]);
                }
            }
            Ok(())
        })();
        if let Err(e) = parts {
            eprintln!("阅读配图局部提取未完成，已保留原页：{e}");
        }
    }
    Ok(content
        .iter()
        .any(|p| p["type"] == "image_url")
        .then(|| Value::Array(content)))
}
pub fn notes(
    ocr: &mut PageOcr,
    payload: &Value,
    task: &Value,
    wanted: &BTreeSet<u32>,
    cfg: &FigureConfig,
    ask: Option<&Ask>,
    mut warn: impl FnMut(&str),
    mut original_pages: Option<&mut Pages>,
) -> String {
    let kind = text(&task["type"]);
    if !matches!(kind, "阅读理解" | "其他英语问题") || wanted.is_empty() {
        return String::new();
    }
    let mut notes = vec![];
    for photo in rows(&payload["image_catalog"]) {
        let t = text(&photo["text"]);
        let Some(n) = photo["image_number"].as_i64() else {
            continue;
        };
        if !rows(&task["images"]).contains(&photo["image_number"])
            || text(&photo["image_path"]).is_empty()
        {
            continue;
        }
        if kind == "其他英语问题" && HAS_BLANK.is_match(t) {
            match blanks::read(ocr, photo, wanted) {
                Ok(v) => notes.extend(v),
                Err(e) => warn(&format!("图{n}的印刷空位补读未完成（{e}），沿用原题文字。")),
            };
            continue;
        }
        if kind != "阅读理解" {
            continue;
        }
        for (num, block) in blocks(t) {
            let opts = options(block);
            let Some((_, first, _)) = opts.first() else {
                continue;
            };
            if !wanted.contains(&num) {
                continue;
            }
            let stem = block[..*first]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let adjacent = opts
                .windows(2)
                .filter(|p| block[p[0].2..p[1].1].trim().is_empty())
                .map(|p| (p[0].0, p[1].0))
                .collect::<BTreeSet<_>>();
            let grid = !adjacent.is_empty()
                && (PICTURE.is_match(&stem)
                    || adjacent.contains(&('A', 'B')) && adjacent.contains(&('C', 'D')));
            if let Some(pages) = original_pages.as_deref_mut()
                && (grid || REFERENCE.is_match(&stem))
            {
                if let Some((_, v)) = pages.iter_mut().find(|(k, _)| *k == n) {
                    v.push(num)
                } else {
                    pages.push((n, vec![num]))
                }
                continue;
            }
            if !grid {
                continue;
            }
            let title = format!("图{n}第{num}题");
            let route = if ROUTE.is_match(&stem) { &stem } else { "" };
            match figures::describe(ocr, photo, num, cfg, ask, route) {
                Ok(Some(value)) => {
                    if route.is_empty() && ASK_HAND.is_match(&stem) {
                        notes.push(format!("{title}所问左右手尚未独立核实。"))
                    }
                    let labels = "ABCD"
                        .chars()
                        .map(|k| {
                            let v = text(&value[k.to_string()]);
                            let v = if route.is_empty() {
                                figures::caption(v, &stem)
                            } else {
                                v.to_owned()
                            };
                            format!("{k}. {v}")
                        })
                        .collect::<Vec<_>>()
                        .join(" | ");
                    notes.push(format!("{title}（原图分格，U2 读图）：{labels}"))
                }
                result => {
                    if let Err(e) = result {
                        eprintln!("配图读图失败：{e}")
                    }
                    warn(&format!("{title}的配图选项未能辨清，已在送模材料中注明。"));
                    notes.push(format!("{title}为配图题，四幅选项图像尚未辨清。"))
                }
            }
        }
    }
    notes.join("\n")
}

#[cfg(test)]
mod part_tests {
    use super::{part_boxes, wide};

    #[test]
    fn fs_vision_087_a_page_is_cut_along_its_longer_side_into_overlapping_parts() {
        // An upright page: three parts top to bottom, each reaching into the next.
        let parts = part_boxes(1200, 1800, 3, false);
        assert_eq!(parts, [[0, 0, 1200, 642], [0, 558, 1200, 1242], [0, 1158, 1200, 1800]]);
        // A page wider than it is tall (two columns photographed together) is cut left to right.
        let across = part_boxes(3000, 2000, 3, false);
        assert_eq!(across, [[0, 0, 1070, 2000], [930, 0, 2070, 2000], [1930, 0, 3000, 2000]]);
        // Asked to keep its lines whole, the same page is cut into bands from top to bottom.
        let bands = part_boxes(3000, 2000, 3, true);
        assert_eq!(bands, [[0, 0, 3000, 713], [0, 620, 3000, 1380], [0, 1287, 3000, 2000]]);
        assert!(wide(3000, 2000) && !wide(1200, 1800) && !wide(1228, 1080));
        // One part is the whole page.
        assert_eq!(part_boxes(900, 1200, 1, false), [[0, 0, 900, 1200]]);
    }
}
