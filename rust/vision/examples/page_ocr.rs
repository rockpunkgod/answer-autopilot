use answer_vision::{detector::PageOcr, photos::load};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{error::Error, io, path::Path};
fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let data: Value = serde_json::from_reader(io::stdin().lock())?;
    let mut ocr = PageOcr::open(
        Path::new(data["runtime"].as_str().unwrap()),
        Path::new(data["models"].as_str().unwrap()),
    )?;
    let mut result = Vec::new();
    if let Some(jobs) = data["fallback"].as_array() {
        for j in jobs {
            let part = answer_vision::photo_url::fallback_photos(
                &mut ocr,
                &j["question"],
                &j["task"],
                j["text"].as_str().unwrap(),
                j["side"].as_u64().unwrap() as u32,
            );
            let block = if let Some(content) = part.as_array() {
                Value::Array(
                    content
                        .iter()
                        .map(|p| {
                            if p["type"] == "image_url" {
                                json!([
                                    "image_url",
                                    format!(
                                        "{:x}",
                                        Sha256::digest(
                                            p["image_url"]["url"].as_str().unwrap().as_bytes()
                                        )
                                    )
                                ])
                            } else {
                                p.clone()
                            }
                        })
                        .collect(),
                )
            } else {
                part
            };
            result.push(block);
        }
        serde_json::to_writer(io::stdout().lock(), &result)?;
        return Ok(());
    }
    for j in data["jobs"].as_array().unwrap() {
        if data["circled_question_numbers"] == true {
            let page = answer_vision::localized_print::Recheck::open(
                &mut ocr,
                Path::new(j[0].as_str().unwrap()),
            )?;
            result.push(json!({
                "dark": page.circled_question_numbers(false, &mut ocr)?,
                "red": page.circled_question_numbers(true, &mut ocr)?
            }));
            continue;
        }
        let p = load(Path::new(j[0].as_str().unwrap()))?;
        if data["writing"] == true {
            let side = j[1].as_u64().unwrap() as u32;
            let path = Path::new(j[0].as_str().unwrap());
            let raw = answer_vision::photo_url::image_part(&p, side)?;
            let cached = answer_vision::photo_url::encode_image(&mut ocr, path, side)?;
            let uncached_text = answer_vision::paper::original_text(&mut ocr, path)?;
            let hash = |v: &str| format!("{:x}", Sha256::digest(v.as_bytes()));
            result.push(json!([
                hash(raw["image_url"]["url"].as_str().unwrap()),
                hash(cached["image_url"]["url"].as_str().unwrap()),
                hash(&uncached_text)
            ]));
        } else if data["handoff"] == true {
            let (angle, upright) = ocr.upright(&p)?;
            let small = answer_vision::photos::thumbnail(&upright, 2200);
            let text =
                answer_vision::paper::paper_text(&ocr.rows(&small, false, false)?, small.width());
            result.push(json!([
                angle,
                format!("{:x}", Sha256::digest(upright.as_raw())),
                format!("{:x}", Sha256::digest(text.as_bytes())),
                text.chars().count()
            ]));
        } else if data["regions"] == true {
            let regions = ocr.regions(&p, j[2].as_bool().unwrap())?;
            let encoded: Vec<_> = regions
                .crops
                .iter()
                .zip(regions.quads)
                .map(|(crop, quad)| {
                    json!([
                        crop.dimensions(),
                        format!("{:x}", Sha256::digest(crop.as_raw())),
                        quad
                    ])
                })
                .collect();
            result.push(json!(encoded));
        } else {
            result.push(json!(ocr.rows(
                &p,
                j[1].as_bool().unwrap(),
                j[2].as_bool().unwrap()
            )?));
        }
    }
    serde_json::to_writer(io::stdout().lock(), &json!(result))?;
    Ok(())
}
