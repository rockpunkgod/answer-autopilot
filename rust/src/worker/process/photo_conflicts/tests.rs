use super::*;
use answer_vision::photos::thumbnail;
use image::{Rgb, RgbImage};
use std::fs;

fn sheet(variant: bool) -> RgbImage {
    RgbImage::from_fn(400, 560, |x, y| {
        let ink = if y < 55 {
            (21..370).contains(&x)
        } else {
            let offset = if variant && y / 22 % 3 == 0 { 16 } else { 0 };
            (19..380).contains(&x) && y % 22 < 8 && (x + offset) % 38 < 22
        };
        Rgb([if ink { 45 } else { 248 }; 3])
    })
}

#[test]
fn fs_vision_032_conflicting_originals() {
    let page_a = sheet(false);
    let page_b = sheet(true);
    let first = thumbnail(&page_a, 280);
    let other = thumbnail(&page_b, 280);
    let mut repeat = first.clone();
    for pixel in repeat.pixels_mut().take(90) {
        *pixel = Rgb([235; 3]);
    }
    let diff = |a: &RgbImage, b: &RgbImage| {
        photos::distance(
            &photos::signature(a, (80, 80)),
            &photos::signature(b, (80, 80)),
        )
    };
    let (same, different, original) = (
        diff(&first, &repeat),
        diff(&first, &other),
        diff(&first, &page_a),
    );
    eprintln!(
        "synthetic fine distances: repeated={same:.3}, different={different:.3}, original={original:.3}"
    );
    assert!(
        same < 0.04 && different > CONFLICT && different - original > WINNING_MARGIN,
        "same={same} different={different} original={original}"
    );

    for case in ["recover", "missing", "repeat", "tie", "cross"] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let thumbs = home.join("thumbs");
        fs::create_dir(&thumbs).unwrap();
        first.save(thumbs.join("11.png")).unwrap();
        (if case == "repeat" { &repeat } else { &other })
            .save(thumbs.join("12.png"))
            .unwrap();
        let root = home.join("synthetic-cache");
        let cache = root
            .join("account/Cache/Image")
            .join(Local::now().format("%Y-%m").to_string());
        fs::create_dir_all(&cache).unwrap();
        let averaged = RgbImage::from_fn(page_a.width(), page_a.height(), |x, y| {
            Rgb(
                [((u16::from(page_a.get_pixel(x, y)[0]) + u16::from(page_b.get_pixel(x, y)[0])) / 2)
                    as u8; 3],
            )
        });
        (if case == "tie" { &averaged } else { &page_a })
            .save(cache.join("left.bmp"))
            .unwrap();
        let old = crate::originals::retain_original(&cache.join("left.bmp"), home).unwrap();
        // A coarse match can have fine distance above 0.12. It participates
        // in the contest instead of failing an absolute fine-distance gate.
        if case == "missing" {
            assert!(diff(&other, &page_a) > 0.12);
            assert_eq!(trusted(&old, &other, home).as_ref(), Some(&old));
        }
        if case == "recover" {
            page_b.save(cache.join("right.bmp")).unwrap();
        }

        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let db = store.connection();
        db.execute("INSERT INTO questions(id,group_name,student,status,grading,plan,context_plan,updated_at)
            VALUES(1,'合成群','甲','CLASSIFIED','旧批改','旧规划','旧材料',12)",[]).unwrap();
        for mid in [11, 12] {
            db.execute(
                "INSERT INTO messages(id,group_name,role,kind,text,image_path,question_id)
                VALUES(?,'合成群','student','image','旧识别',?,1)",
                params![mid, old.to_str()],
            )
            .unwrap();
        }
        if case == "cross" {
            // The first two originally shared another file. Rematching them
            // must include the existing third claimant of the cache result.
            let initial = home.join("blend.bmp");
            averaged.save(&initial).unwrap();
            let initial = crate::originals::retain_original(&initial, home).unwrap();
            db.execute("UPDATE messages SET image_path=?", [initial.to_str()]).unwrap();
            other.save(thumbs.join("13.png")).unwrap();
            db.execute("INSERT INTO messages(id,question_id,group_name,role,kind,image_path)
                VALUES(13,1,'合成群','student','image',?)", [old.to_str()]).unwrap();
        }
        let mut row = rows(db, "SELECT * FROM questions WHERE id=1", [])
            .unwrap()
            .pop()
            .unwrap();
        assert!(
            check(&mut store, &mut row, &thumbs, home, &root, 72, |p| {
                if p == old {
                    "甲页新识别".into()
                } else {
                    "乙页新识别".into()
                }
            })
            .unwrap()
        );
        let db = store.connection();
        let pages = rows(db, "SELECT * FROM messages ORDER BY id", []).unwrap();
        let warnings: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE level='WARN' AND question_id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if case == "cross" {
            assert!(warnings > 0);
            assert_eq!(pages[0]["image_path"], old.to_str().unwrap());
            assert!(pages[1]["image_path"].is_null() && pages[2]["image_path"].is_null());
            continue;
        }
        assert_eq!(warnings, i64::from(case != "repeat"), "{case}");
        if case == "repeat" {
            assert_eq!(row["status"], "CLASSIFIED");
            assert!(
                pages
                    .iter()
                    .all(|p| p["text"] == "旧识别" && p["image_path"] == old.to_str().unwrap())
            );
            continue;
        }
        assert_eq!(row["status"], "READY");
        for key in ["grading", "plan", "context_plan"] {
            assert!(row[key].is_null());
        }
        if case == "tie" {
            assert!(
                pages
                    .iter()
                    .all(|p| p["image_path"].is_null() && p["text"] == MISSING)
            );
            continue;
        }
        if case == "recover" {
            assert_eq!(pages[0]["text"], "甲页新识别");
            assert_eq!(pages[1]["text"], "乙页新识别");
            let kept = Path::new(s(&pages[1]["image_path"]));
            assert!(kept.starts_with(home.join("originals")));
            assert_eq!(
                fs::read(kept).unwrap(),
                fs::read(cache.join("right.bmp")).unwrap()
            );
            assert_ne!(pages[0]["image_path"], pages[1]["image_path"]);
        } else {
            assert_eq!(pages[0]["image_path"], old.to_str().unwrap());
            assert_eq!(pages[0]["text"], "甲页新识别");
            assert!(pages[1]["image_path"].is_null() && pages[1]["text"] == MISSING);
            // A reader may fill the disputed path and OCR again between the
            // worker's verification and its construction of the model payload.
            db.execute(
                "UPDATE messages SET image_path=?,text='回填的旧识别' WHERE id=12",
                [old.to_str()],
            )
            .unwrap();
            let refilled = rows(db, "SELECT * FROM messages ORDER BY id", []).unwrap();
            let mut q = json!({"id":1,"parts":refilled,"image_catalog":refilled,"history":[]});
            for key in ["parts", "image_catalog"] {
                q[key]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":13,"kind":"image","image_number":3,"text":"可用题页"}));
            }
            exclude_missing(&store, &mut q).unwrap();
            for key in ["parts", "image_catalog"] {
                assert_eq!(q[key].as_array().unwrap().len(), 2);
                assert_eq!(q[key][0]["id"], 11);
                assert_eq!(q[key][0]["text"], "甲页新识别");
                assert_eq!(
                    q[key][1],
                    json!({"id":13,"kind":"image","image_number":2,"text":"可用题页"})
                );
            }
            assert_eq!(q["missing_originals"], json!([12]));
            request_only(&store, &row, "READY", true).unwrap();
            let reply = rows(db, "SELECT status,answer FROM questions WHERE id=1", [])
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(reply["status"], "ANSWERED");
            assert_eq!(reply["answer"], REQUEST);
            // A genuinely different original supplied with the resend can
            // release its own marker without reviving another missing page.
            page_b.save(cache.join("right.bmp")).unwrap();
            let new = crate::originals::retain_original(&cache.join("right.bmp"), home).unwrap();
            db.execute("INSERT INTO messages(id,question_id,group_name,kind,role,image_path) VALUES(13,1,'合成群','image','student',?)",[new.to_str()]).unwrap();
            db.execute("UPDATE questions SET status='READY' WHERE id=1", [])
                .unwrap();
            assert!(
                check(&mut store, &mut row, &thumbs, home, &root, 72, |_| {
                    "重新核实".into()
                })
                .unwrap()
            );
            let recovered = rows(
                store.connection(),
                "SELECT image_path,text FROM messages WHERE id=12",
                [],
            )
            .unwrap();
            assert_eq!(recovered[0]["image_path"], new.to_str().unwrap());
            assert_eq!(recovered[0]["text"], "重新核实");
            assert!(store.get("unverified_original:12").unwrap().is_none());
            assert!(store.get("unverified_original:11").unwrap().is_none());
        }
    }
}
