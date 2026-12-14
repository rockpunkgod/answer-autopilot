use super::*;
use image::Rgb;
fn draw(p: &mut RgbImage, points: &[(i32, i32)], rgb: [u8; 3], radius: i32) {
    for seg in points.windows(2) {
        let [(ax, ay), (bx, by)] = [seg[0], seg[1]];
        let n = (ax - bx).abs().max((ay - by).abs());
        for i in 0..=n {
            for dx in -radius..=radius {
                for dy in -radius..=radius {
                    let x = ax + (bx - ax) * i / n + dx;
                    let y = ay + (by - ay) * i / n + dy;
                    p.put_pixel(x as u32, y as u32, Rgb(rgb));
                }
            }
        }
    }
}
fn paper(cross: bool, dim: bool, offset: i32) -> (RgbImage, Vec<Row>, Value) {
    let bg = if dim { 94 } else { 245 };
    let mut image = RgbImage::from_pixel(680, 301, Rgb([bg; 3]));
    let mut table = Vec::new();
    for i in 0..5 {
        let y = 90 + 40 * i;
        let label = if i == 2 {
            ".. coast".to_owned()
        } else {
            format!("{}. A. road", i + 7)
        };
        table.push((
            [if i == 2 { 131 } else { 165 }, y - 16, 303, y + 16],
            label,
            0.96,
        ));
        for (x, t) in [(350, "B. gate"), (460, "C. house"), (574, "D. hill")] {
            table.push(([x, y - 16, x + 84, y + 16], t.to_owned(), 0.97));
        }
    }
    let pen = if dim { [85, 53, 55] } else { [213, 33, 47] };
    let x = 138 + offset;
    draw(
        &mut image,
        &[(x, 156), (x + 16, 162), (x + 4, 184), (x, 161)],
        pen,
        1,
    );
    if cross {
        let ink = if dim { [69,51,52] } else { [172,130,136] };
        draw(&mut image, &[(177, 152), (197, 188)], ink, 1);
        draw(&mut image, &[(178, 188), (196, 152)], ink, 1);
    }
    draw(
        &mut image,
        &[
            (193, 163),
            (189, 159),
            (181, 162),
            (177, 172),
            (180, 179),
            (190, 180),
            (193, 176),
        ],
        [17; 3],
        1,
    );
    let v = json!({"status":"GRADED","materials":[{"type":"完形填空","items":[
        {"number":8,"student":"D","mark":"对"},
        {"number":"9","student":"A","mark":"未批改"},
        {"number":"10","student":"D","mark":"错","correction":"A"}
    ]}]});
    (image, table, v)
}
fn read(left: &str, right: &str) -> Vec<(String, f64)> {
    vec![
        ("C".into(), 0.99),
        ("C".into(), 0.97),
        (left.into(), 0.59),
        (right.into(), 0.55),
    ]
}
#[test]
fn fs_vision_079_dim_margin_pair_attaches_to_one_damaged_cloze_row() {
    for (dim, offset, note) in [
        (true, 0, ""),
        (false, -12, "按原图选项表逐行核对"),
        (true, 8, "缓存"),
    ] {
        let (image, table, mut v) = paper(true, dim, offset);
        v["note"] = note.into();
        v["mark_geometry_checked"] = CHECK_VERSION.into();
        let previous = v.clone();
        assert!(eligible(&v));
        let mut reads = 0;
        apply(&mut v, &image, &table, |imgs| {
            reads += 1;
            assert_eq!(imgs.len(), 4);
            Ok(read("D", "D"))
        })
        .unwrap();
        let rows = &v["materials"][0]["items"];
        assert_eq!(reads, 1, "{dim} {offset}");
        assert_eq!(rows[1]["student"], "C");
        assert_eq!(rows[1]["correction"], "D");
        assert_eq!(rows[1]["mark"], "错");
        assert_eq!(rows[1]["cloze_margin_verified"], true);
        for i in [0, 2] {
            assert_eq!(rows[i], previous["materials"][0]["items"][i]);
        }
        assert!(!eligible(&v));
    }
}

#[test]
fn fs_vision_080_ambiguous_or_unstruck_marks_are_not_corrections() {
    for case in 0..8 {
        let (mut image, table, mut v) = paper(case != 0, true, 0);
        let item = v["materials"][0]["items"][1].clone();
        match case {
            1 => v["materials"][0]["items"]
                .as_array_mut()
                .unwrap()
                .push(item),
            2 => v["original_review"] = true.into(),
            3 => v["materials"][0]["items"][1]["paired_mark_verified"] = true.into(),
            4 => {
                // A downward pointing triangle has a horizontal cap and no upright stem.
                for y in 151..190 {
                    for x in 108..169 {
                        image.put_pixel(x, y, Rgb([94; 3]));
                    }
                }
                draw(
                    &mut image,
                    &[(136, 156), (154, 156), (145, 184), (136, 156)],
                    [85, 53, 55],
                    1,
                );
            }
            5 => v["materials"][0]["items"][1]["correction"] = "B".into(),
            6 => v["materials"][0]["items"][1]["mark"] = "对".into(),
            _ => (),
        }
        let old = v["materials"].clone();
        if eligible(&v) {
            apply(&mut v, &image, &table, |_| {
                Ok(read("D", if case == 7 { "A" } else { "D" }))
            })
            .unwrap();
        }
        assert_eq!(v["materials"], old, "case={case}");
    }
}

#[test]
fn fs_vision_081_recheck_missing_rows_and_protect_explicit_numbers(){
    let (image,mut table,mut v)=paper(true,true,0);
    let section=&mut v["materials"][0]["items"][1];
    section["original_uncertain"]=true.into();
    section["correction_unclear"]=true.into();
    let old=v.clone();
    apply(&mut v,&image,&[],|_|panic!()).unwrap();
    assert_eq!(v,old);
    let mut wrong=v.clone();
    table[8].1="12. coast".into();
    apply(&mut wrong,&image,&table,|_|panic!()).unwrap();
    assert_eq!(wrong["materials"],old["materials"]);
    table[8].1="9. coast".into();
    apply(&mut v,&image,&table,|_|Ok(read("D","D"))).unwrap();
    let corrected=&v["materials"][0]["items"][1];
    assert!(corrected.get("original_uncertain").is_none());
    assert!(corrected.get("correction_unclear").is_none());
    assert_eq!(corrected["correction"],"D");
    v["cloze_margin_checked"]=0.into();
    assert!(eligible(&v));
    let mut calls=0;
    apply(&mut v,&image,&table,|_|{calls+=1;Ok(read("D","D"))}).unwrap();
    assert_eq!(calls,1);
    assert!(!eligible(&v));
    v["cloze_margin_checked"]=0.into();
    v["materials"][0]["items"][1]["paired_mark_verified"]=true.into();
    assert!(!eligible(&v));
}

#[test]
fn fs_vision_082_dark_cross_without_coloured_arms_does_not_assign_a_grade(){
    let (mut image,table,mut v)=paper(true,false,0);
    for pixel in image.pixels_mut(){
        if pixel.0==[172,130,136]{*pixel=Rgb([137;3]);}
    }
    let before=v["materials"].clone();
    apply(&mut v,&image,&table,|_|panic!("unexpected glyph read")).unwrap();
    assert_eq!(v["materials"],before);
}

