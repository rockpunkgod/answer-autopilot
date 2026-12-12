use super::*;
use crate::{checked_papers, grade_inputs, grading};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    thread,
    time::Instant,
};

unsafe extern "C" {
    fn aa_choice_route(
        rgb: *const u8,
        w: i32,
        h: i32,
        boxes: *const i32,
        count: i32,
        origin: i32,
        stations: *const i32,
        n: i32,
        visits: *mut i32,
        direction: *mut i32,
    ) -> i32;
}
pattern!(NAMES, r"^[A-Z][a-z]+(?:[ -][A-Z][a-z]+)+$");
pattern!(HANDS, r"([左右]手)(中?[握持拿提捏举擎抓执])");
pattern!(
    COUNT,
    r"(?:约|大约)?([零一二两三四五六七八九十百\d]+)([个件枚只口根颗座条盏把面支层排])"
);
pattern!(
    ASK_COUNT,
    r"(?i)\b(?:how many|number of|count|exactly|quantity)\b"
);

pub(super) fn caption(desc: &str, stem: &str) -> String {
    let mut seen = BTreeMap::new();
    let hands = HANDS.replace_all(desc, |c: &regex::Captures| {
        let next = if seen.is_empty() {
            "一只手"
        } else {
            "另一只手"
        };
        format!("{}{}", seen.entry(c[1].to_owned()).or_insert(next), &c[2])
    });
    let asks = ASK_COUNT.is_match(stem);
    COUNT
        .replace_all(&hands, |c: &regex::Captures| {
            if matches!(&c[1], "一" | "二" | "两" | "1" | "2") {
                c[0].to_owned()
            } else if asks {
                format!("据单次读图约{}{}", &c[1], &c[2])
            } else {
                format!("多{}", &c[2])
            }
        })
        .into_owned()
}
fn station_trace(ocr: &mut PageOcr, tile: &RgbImage, item: &Value) -> PhotoResult<Option<String>> {
    let lines = ocr.rows(tile, true, true)?;
    let start = text(&item["start"]);
    let target = key(start);
    let sources = lines
        .iter()
        .enumerate()
        .filter(|(_, (_, t, _))| !target.is_empty() && key(t) == target)
        .map(|(i, _)| i as i32)
        .collect::<Vec<_>>();
    let [source] = sources.as_slice() else {
        return Ok(None);
    };
    let boxes = lines.iter().map(|r| r.0).collect::<Vec<_>>();
    let placed = lines
        .iter()
        .enumerate()
        .filter(|(_, (_, t, _))| key(t) != target && NAMES.is_match(t))
        .map(|(i, _)| i as i32)
        .collect::<Vec<_>>();
    let mut visits = vec![-1; placed.len()];
    let mut dir = 0;
    let topology = unsafe {
        aa_choice_route(
            tile.as_ptr(),
            tile.width() as i32,
            tile.height() as i32,
            boxes.as_ptr().cast(),
            boxes.len() as i32,
            *source,
            placed.as_ptr(),
            placed.len() as i32,
            visits.as_mut_ptr(),
            &mut dir,
        )
    };
    let side = match dir {
        1 => "右",
        -1 => "左",
        _ => "",
    };
    let shape = match topology {
        1 => "闭合回到起点",
        2 if item["loop"] == "开放" && item["first"] == side => "开放，线路从起点仅向一侧延伸",
        _ => return Ok(None),
    };
    let first = if side.is_empty() {
        "初段方向未核实".into()
    } else {
        format!("初段向图{side}")
    };
    let mut stops = String::new();
    for (i, &j) in placed.iter().enumerate() {
        let result = match visits[i] {
            1 => " 的标点与起点有线相连",
            0 => " 的标点与起点没有连线",
            _ => continue,
        };
        stops += &format!("，{}{result}", lines[j as usize].1)
    }
    Ok(Some(format!(
        "{start}起，{first}，{shape}{stops}（原图连线核实）。"
    )))
}
fn keys(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 4 && ["A", "B", "C", "D"].iter().all(|&k| o.contains_key(k)))
}
fn lock(path: &Path) -> PhotoResult<File> {
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let stop = Instant::now() + Duration::from_secs(3);
    loop {
        match f.try_lock() {
            Ok(()) => {
                if f.metadata()?.len() == 0 {
                    f.write_all(b"0")?;
                    f.flush()?;
                }
                return Ok(f);
            }
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < stop => {
                thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e.into()),
        }
    }
}
const PLAIN: &str = "请只描述四张选择题插图中看得见的主体、数量、形状、方位和印着的字。每张一句中文；不能辨清的写看不清。黑白图只写形状与明暗，重复物体数量不清写多个，不推测材质、颜色或用途。只返回 JSON，键 A、B、C、D，值为各图描述。";
const ROUTE_TEXT: &str = "。先在每幅图找到起点，分别检查左右两支线上最靠近它的箭头尖端；沿尖端离开起点的方向走。每幅图独立填写 JSON：键为 A/B/C/D，每项为对象，start=起点地名，first=第一段朝图左还是图右（只填左/右/上/下/不清），path=一句话说明线经过的地点以及最后落在哪里，loop=闭合/开放/不清。若该地点的点不接在线上，写清。不要列背景地名。";
fn retryable(msg: &str) -> bool {
    if let Some(code) = msg
        .strip_prefix("HTTP_")
        .and_then(|n| n.parse::<u16>().ok())
    {
        return code >= 500 || matches!(code, 408 | 425 | 429);
    }
    !matches!(msg, "U2_API_KEY_MISSING" | "U2 API 地址无效")
}
pub(super) fn describe(
    ocr: &mut PageOcr,
    photo: &Value,
    n: u32,
    cfg: &FigureConfig,
    ask: Option<&Ask>,
    route: &str,
) -> PhotoResult<Option<Value>> {
    let path = Path::new(text(&photo["image_path"]));
    let digest = checked_papers::fingerprint(path).ok();
    let Some(digest) = digest else {
        return Ok(None);
    };
    let view = if route.is_empty() {
        "grid-v1".into()
    } else {
        format!("route-v4:{route}")
    };
    let filename = format!(
        "figure-{:x}.json",
        Sha256::digest(format!("{view}:{digest}:{n}:{}", cfg.u2_model).as_bytes())
    );
    let base = cfg.data_dir.join("u2-grade");
    fs::create_dir_all(&base)?;
    let cache = base.join(filename);
    let _lock = lock(&cache.with_extension("lock"))?;
    if let Some(prior) = fs::read(&cache)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        && prior["sha256"] == digest
        && prior["number"] == n
        && keys(&prior["options"])
    {
        return Ok(Some(prior["options"].clone()));
    }
    let Some(ask) = ask.filter(|_| cfg.u2_enabled) else {
        return Ok(None);
    };
    let source = upright(ocr, path)?;
    let page = photos::thumbnail(&source, 2200);
    let rows = ocr.rows(&page, true, true)?;
    let tiles = quadrants(&page, n, &rows);
    if tiles.is_empty() {
        return Ok(None);
    }
    let prompt = if route.is_empty() {
        PLAIN.into()
    } else {
        format!("只观察箭头，不解题。题干用于确定要从哪里开始读：{route}{ROUTE_TEXT}")
    };
    let mut content = vec![json!({"type":"text","text":prompt})];
    for (letter, tile) in "ABCD".chars().zip(&tiles) {
        content.extend([
            json!({"type":"text","text":format!("原卷选项 {letter}")}),
            json!({"type":"image_url","image_url":{"url":grade_inputs::url(tile,92,1.)?}}),
        ])
    }
    let request = json!([{"role":"user","content":content}]);
    let end = Instant::now() + cfg.u2_timeout.min(Duration::from_secs(75));
    let mut opts = Value::Null;
    for attempt in 0..2 {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.as_secs() < 1 {
            return Ok(None);
        }
        let read = ask(
            &request,
            Some("none"),
            Some(remaining.min(Duration::from_secs(55))),
            1,
        )
        .and_then(|raw| Ok(grading::response_json(&raw)?));
        match read {
            Ok(v) if keys(&v) => {
                opts = v;
                break;
            }
            Ok(_) => (),
            Err(e) if attempt == 0 && retryable(&e.to_string()) => (),
            Err(e) => return Err(e),
        }
    }
    if !keys(&opts) {
        return Ok(None);
    }
    if !route.is_empty() {
        for (letter, tile) in "ABCD".chars().zip(&tiles) {
            let k = letter.to_string();
            let item = &opts[&k];
            if !matches!(text(&item["first"]), "左" | "右" | "上" | "下" | "不清")
                || !matches!(text(&item["loop"]), "闭合" | "开放" | "不清")
                || ["start", "path"]
                    .iter()
                    .any(|&f| !(1..=150).contains(&text(&item[f]).chars().count()))
            {
                return Ok(None);
            }
            let traced = station_trace(ocr, tile, item)?.unwrap_or_else(|| {
                format!(
                    "{}起；U2 单次读图记录（原图连线未能交叉核实）：首段{}，线路{}，{}",
                    text(&item["start"]),
                    text(&item["first"]),
                    text(&item["loop"]),
                    text(&item["path"])
                )
            });
            opts[k] = traced.into();
        }
    }
    if opts
        .as_object()
        .unwrap()
        .values()
        .any(|v| !(1..=300).contains(&text(v).trim().chars().count()))
    {
        return Ok(None);
    }
    let (mut temp, target) = photos::stage_beside(&cache)?;
    serde_json::to_writer(
        &mut temp,
        &json!({"sha256":digest,"number":n,"options":opts}),
    )?;
    temp.flush()?;
    temp.persist(target)?;
    Ok(Some(opts))
}
