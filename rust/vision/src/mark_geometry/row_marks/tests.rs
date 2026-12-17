use super::*;

fn row(b: BoxRect, s: &str) -> Row {
    (b, s.to_owned(), 0.95)
}
fn check(v: &mut Value, lines: &[Row], boxes: &[BoxRect], shapes: &[Shape]) {
    assert!(eligible(v));
    apply(v, assignments(v, lines, boxes, shapes));
}
fn item(v: &Value, material: usize, n: i32) -> &Value {
    rows(&v["materials"][material]["items"])
        .iter()
        .find(|r| number(r) == n.to_string())
        .unwrap()
}

#[test]
fn review_row_cases() {
    let Some(path) = std::env::var_os("AA_ROW_CASES") else {
        return;
    };
    let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let grades = |v: &Value| {
        let mut map = BTreeMap::<String, Vec<[String; 2]>>::new();
        for ((m, _), r) in items(v) {
            map.entry(format!("{m}/{}", number(r))).or_default().push([
                text(&r["mark"]).to_owned(),
                text(&r["correction"]).to_owned(),
            ]);
        }
        map
    };
    let mut counts = BTreeMap::new();
    let mut failures = Vec::new();
    for case in cases {
        let rows = serde_json::from_value::<Vec<Row>>(case["rows"].clone()).unwrap();
        let boxes = serde_json::from_value::<Vec<BoxRect>>(case["boxes"].clone()).unwrap();
        let shapes: Vec<_> = case["shapes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| match text(s).split('(').next().unwrap() {
                "Tick" => Shape::Tick(0., 0.),
                "Stroke" => Shape::Stroke,
                "Patch" => Shape::Patch,
                "Other" => Shape::Other,
                s => panic!("unknown shape {s}"),
            })
            .collect();
        let mut v = case["record"].clone();
        let mut expected = grades(&v);
        let plans = assignments(&v, &rows, &boxes, &shapes);
        apply(&mut v, plans);
        let outcome = grades(&v);
        let kind = if case["expect"]["same"] == true {
            "same"
        } else if case["expect"]["either"] == true {
            "either"
        } else {
            for (key, grade) in case["expect"]["changes"].as_object().unwrap() {
                let grade: [String; 2] = serde_json::from_value(grade.clone()).unwrap();
                let values = expected
                    .entry(key.clone())
                    .or_insert_with(|| vec![grade.clone()]);
                values.fill(grade);
            }
            "changes"
        };
        let ok = kind == "either" || outcome == expected;
        let tally = counts.entry(kind).or_insert((0, 0));
        tally.0 += usize::from(ok);
        tally.1 += 1;
        if !ok {
            for key in expected
                .keys()
                .chain(outcome.keys())
                .collect::<BTreeSet<_>>()
            {
                if expected.get(key) != outcome.get(key) {
                    eprintln!(
                        "{} {kind} {key}: expected {:?}, got {:?}",
                        text(&case["case"]),
                        expected.get(key),
                        outcome.get(key)
                    );
                }
            }
            failures.push(case["case"].clone());
        }
    }
    eprintln!("{counts:?}");
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn fs_vision_036_stem_margin() {
    let lines = [
        row([185, 1165, 620, 1200], "13. Why was the gate closed?"),
        row([193, 1335, 640, 1369], "14. Where did the team wait?"),
    ];
    let rects = [[674, 1317, 811, 1382]];
    let old = json!({"mark_geometry_checked":8,"red_marks":1,"materials":[{"type":"阅读理解","items":[
        {"number":13,"mark":"错","correction":"C","student":"D","ids":[1]},
        {"number":14,"mark":"未批改","student":"B","ids":[]}
    ]}]});
    assert!(needs_saved_check(&old));
    let mut v = old.clone();
    check(&mut v, &lines, &rects, &[Shape::Other]);
    assert_eq!(
        item(&v, 0, 13),
        &json!({"number":13,"mark":"未批改","student":"D","ids":[],
        "correction":"","evidence":"原判所用红笔在第14题那一行"})
    );
    assert_eq!(
        item(&v, 0, 14),
        &json!({"number":14,"mark":"错","student":"B","ids":[1],
        "correction":"C","evidence":"红笔写在印刷第14题这一行"})
    );
    for (p, flag) in [
        ((0, 0), "paired_mark_verified"),
        ((0, 0), "margin_letter_verified"),
        ((0, 1), "margin_original_verified"),
    ] {
        let mut v = old.clone();
        at_mut(&mut v, p)[flag] = true.into();
        let before = v.clone();
        check(&mut v, &lines, &rects, &[Shape::Other]);
        assert_eq!(v, before);
    }
    let mut v = old.clone();
    at_mut(&mut v, (0, 0))["ids"] = json!([1, 2]);
    at_mut(&mut v, (0, 1))["student"] = "C".into();
    check(
        &mut v,
        &lines,
        &[rects[0], [10, 40, 30, 70]],
        &[Shape::Other; 2],
    );
    assert_eq!(item(&v, 0, 13)["ids"], json!([2]));
    assert_eq!(item(&v, 0, 13)["mark"], "错");
    assert_eq!(item(&v, 0, 14)["correction"], "C");
    assert_eq!(item(&v, 0, 14)["student"], "?");
    assert_eq!(item(&v, 0, 14)["original_uncertain"], true);
    let mut v = old.clone();
    check(&mut v, &lines, &rects, &[Shape::Tick(700., 1350.)]);
    assert_eq!(v, old);
    let ambiguous = [
        row([193, 1315, 640, 1349], "14. Where did the team wait?"),
        row([205, 1350, 622, 1384], "15. Who carried the lamp?"),
    ];
    check(&mut v, &ambiguous, &rects, &[Shape::Other]);
    assert_eq!(v, old);
    v["materials"][0]["items"][0]["mark"] = "对".into();
    v["margin_ink_checked"] = 2.into();
    check(&mut v, &lines, &rects, &[Shape::Other]);
    assert_eq!(item(&v, 0, 14)["correction_unclear"], true);
    assert_eq!(item(&v, 0, 14)["correction"], "");
    assert!(v["margin_ink_checked"].is_null());
}

#[test]
fn fs_vision_037_cloze_mark_groups() {
    let mut lines = Vec::new();
    for (i, (x, y, r, b, label)) in [
        (185, 653, 365, 695, "21. A. blue"),
        (184, 697, 391, 734, "A22. A. yellow"),
        (180, 734, 361, 773, "23. A. green"),
        (205, 773, 399, 811, "④A. purple"),
        (194, 817, 377, 851, "25. A. silver"),
        (153, 851, 369, 894, "D26K bronze"),
        (180, 896, 348, 929, "C27..A. teal"),
        (180, 929, 405, 972, "28. A amber"),
        (196, 974, 395, 1008, "29. A. black"),
        (189, 1013, 386, 1048, "30. A. orange"),
        (169, 1048, 408, 1090, "C3A. white"),
        (150, 1084, 416, 1136, "B32. A. gold"),
        (170, 1129, 403, 1173, "B33. A. violet"),
        (200, 1170, 386, 1206, "34.A. pink"),
    ]
    .into_iter()
    .enumerate()
    {
        lines.push(row([x, y, r, b], label));
        if [21, 22, 23, 24, 25, 31].contains(&(21 + i)) {
            lines.push(row([520, y + 2, 678, b], "B. lake"));
        } else if i + 21 == 26 {
            lines.push(row([505, 852, 682, 898], ". creek"));
        }
        if [21, 24, 26, 31].contains(&(21 + i)) {
            lines.push(row([835, y + 1, 982, b], "C. pond"));
            lines.push(row([1150, y, 1275, b], "D. pool"));
        }
    }
    let boxes = [
        [187, 771, 256, 820],
        [146, 844, 223, 904],
        [163, 1058, 190, 1087],
        [187, 1047, 250, 1110],
    ];
    let mut primary: Vec<_> = (25..=35)
        .map(|n| json!({"number":n,"student":"C","mark":"未批改","correction":"","ids":[]}))
        .collect();
    extend(
        &mut primary[0],
        &json!({"mark":"错","student":"A","ids":[2],"correction":"D"}),
    );
    extend(&mut primary[1], &json!({"mark":"对","ids":[3]}));
    primary[6]["ids"] = json!([4]);
    let mut duplicate = primary[1..].to_vec();
    extend(&mut duplicate[0], &json!({"mark":"未批改","ids":[]}));
    let mut v = json!({"mark_geometry_checked":8,"red_marks":4,"materials":[
        {"type":"完形填空","items":primary},{"type":"完形填空","items":duplicate},
        {"type":"语法填空","items":[{"number":24,"student":"his","mark":"对","ids":[]}]}
    ]});
    assert!(needs_saved_check(&v));
    let grammar = v["materials"][2].clone();
    check(&mut v, &lines, &boxes, &[Shape::Other; 4]);
    for (n, student, corr, ids) in [
        (24, "?", "", vec![1]),
        (26, "C", "D", vec![2]),
        (31, "C", "", vec![3, 4]),
    ] {
        let r = item(&v, 0, n);
        assert_eq!(r["mark"], "错");
        assert_eq!(r["student"], student);
        assert_eq!(r["correction"], corr);
        assert_eq!(truthy(&r["correction_unclear"]), corr.is_empty());
        assert_eq!(r["ids"], json!(ids));
        assert_eq!(r["evidence"], format!("红笔写在印刷第{n}题这一行"));
    }
    assert_eq!(item(&v, 0, 24)["original_uncertain"], true);
    assert_eq!(item(&v, 0, 25)["mark"], "未批改");
    assert_eq!(item(&v, 0, 25)["student"], "A");
    assert_eq!(item(&v, 0, 25)["correction"], "");
    assert_eq!(item(&v, 0, 25)["ids"], json!([]));
    assert_eq!(item(&v, 1, 31)["ids"], json!([]));
    assert_eq!(item(&v, 1, 31)["mark"], "未批改");
    assert_eq!(v["materials"][2], grammar);
    let once = v.clone();
    check(&mut v, &lines, &boxes, &[Shape::Other; 4]);
    assert_eq!(v, once);
    // A clearly printed but inconsistent number must not be extrapolated over.
    let cell = lines
        .iter_mut()
        .find(|(_, s, _)| s.starts_with("④"))
        .unwrap();
    cell.1 = "42. A. purple".into();
    assert!(layout::owner(boxes[0], &layout::lines(&lines), &lines).is_none());
}

#[test]
fn fs_vision_037_touching_tick_is_part_of_correction() {
    let lines = [row([100, 200, 500, 240], "14. Where did they meet?")];
    let boxes = [[140, 200, 170, 240], [168, 202, 195, 239]];
    let shapes = [Shape::Tick(150., 230.), Shape::Other];
    let mut v = json!({"red_marks":2,"materials":[{"type":"阅读理解","items":[
        {"number":14,"student":"B","mark":"未批改","ids":[]}
    ]}]});
    let mut isolated = v.clone();
    isolated["red_marks"] = 1.into();
    let before = isolated.clone();
    check(&mut isolated, &lines, &boxes[..1], &shapes[..1]);
    assert_eq!(isolated, before);
    check(&mut v, &lines, &boxes, &shapes);
    let result = item(&v, 0, 14);
    assert_eq!(result["mark"], "错");
    assert_eq!(result["correction"], "");
    assert_eq!(result["correction_unclear"], true);
    assert_eq!(result["ids"], json!([1, 2]));
}

#[test]
fn fs_vision_036_verified_rows_excluded_from_assignments() {
    let lines = [
        row([100, 200, 500, 240], "14. Where did they meet?"),
        row([100, 400, 500, 440], "16. Who opened the gate?"),
    ];
    let boxes = [
        [520, 200, 560, 240],
        [520, 400, 560, 440],
        [520, 300, 560, 340],
    ];
    let shapes = [Shape::Other; 3];
    let old = json!({"red_marks":3,"materials":[{"type":"阅读理解","items":[
        {"number":13,"student":"A","mark":"错","correction":"C","ids":[1]},
        {"number":14,"student":"B","mark":"错","correction":"D","ids":[3]},
        {"number":15,"student":"A","mark":"错","correction":"B","ids":[2]},
        {"number":16,"student":"C","mark":"未批改","ids":[]}
    ]}]});
    for (p, flag) in [
        ((0, 0), "paired_mark_verified"),
        ((0, 1), "margin_original_verified"),
    ] {
        let mut v = old.clone();
        at_mut(&mut v, p)[flag] = true.into();
        let before = v.clone();
        let plans = assignments(&v, &lines, &boxes, &shapes);
        // Check the planning guard itself, before apply's independent recheck.
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].number, 16);
        assert_eq!(plans[0].ids, BTreeSet::from([2]));
        apply(&mut v, plans);
        assert_eq!(item(&v, 0, 13), item(&before, 0, 13));
        assert_eq!(item(&v, 0, 14), item(&before, 0, 14));
        assert_eq!(item(&v, 0, 15)["mark"], "未批改");
        assert_eq!(item(&v, 0, 15)["ids"], json!([]));
        assert_eq!(item(&v, 0, 16)["mark"], "错");
        assert_eq!(item(&v, 0, 16)["correction"], "B");
        assert_eq!(item(&v, 0, 16)["ids"], json!([2]));
    }
}

fn unanswered(numbers: &[i32], kind: &str) -> Value {
    let items: Vec<_> = numbers
        .iter()
        .map(|n| json!({"number":n,"mark":"未批改","student":"B","ids":[]}))
        .collect();
    json!({"materials":[{"type":kind,"items":items}]})
}

#[test]
fn fs_vision_036_numbered_examples_and_word_answers() {
    let boxes = [[320, 100, 365, 143]];
    let mut v = unanswered(&[3, 4], "阅读理解");
    let example = [row(
        [30, 100, 310, 140],
        "3. Beyond the ridge stood a quiet village.",
    )];
    assert!(assignments(&v, &example, &boxes, &[Shape::Other]).is_empty());
    let question = [row([30, 100, 310, 140], "3. Which path led home?")];
    assert_eq!(assignments(&v, &question, &boxes, &[Shape::Other]).len(), 1);
    for r in v["materials"][0]["items"].as_array_mut().unwrap() {
        r["student"] = "north".into();
    }
    assert!(assignments(&v, &question, &boxes, &[Shape::Other]).is_empty());
    v["materials"][0]["type"] = "语法填空".into();
    assert!(assignments(&v, &question, &boxes, &[Shape::Other]).is_empty());
}

#[test]
fn fs_vision_036_word_material_cannot_supply_missing_choice_items() {
    // Numbered vocabulary examples can themselves contain a question or a blank.
    // Missing item numbers must not be filled in from a word-answer material.
    let lines = [
        row([30, 100, 310, 140], "3. So bright was the moon that we could see ____"),
        row([30, 240, 310, 280], "5. How peaceful the forest looks! ____"),
    ];
    let boxes = [[120, 111, 190, 147], [320, 240, 365, 280]];
    // Deliberately use Other: the material gate must work even if the ink
    // classifier did not recognize the underline or annotation.
    let shapes = [Shape::Other; 2];
    for kind in ["阅读理解", "其他"] {
        let mut v = unanswered(&[4, 6], kind);
        let plans = assignments(&v, &lines, &boxes, &shapes);
        assert_eq!(plans.iter().map(|p| p.number).collect::<Vec<_>>(), [3, 5]);
        for r in v["materials"][0]["items"].as_array_mut().unwrap() {
            r["student"] = "lantern".into();
        }
        let before = v.clone();
        assert!(assignments(&v, &lines, &boxes, &shapes).is_empty());
        check(&mut v, &lines, &boxes, &shapes);
        assert_eq!(v, before);
    }
}

#[test]
fn fs_vision_036_stroke_and_patch_are_not_corrections() {
    let lines = [
        row([30, 100, 310, 140], "3. Which path reached the lake?"),
        row([30, 240, 310, 280], "5. Why did the lights go out?"),
    ];
    // Both boxes fit the row owner's geometry; only the shape rules exclude them.
    let boxes = [[115, 104, 185, 138], [320, 240, 365, 280]];
    let mut v = unanswered(&[3, 4, 5], "阅读理解");
    extend(at_mut(&mut v, (0, 1)), &json!({"mark":"错","correction":"D","ids":[2]}));
    let plans = assignments(&v, &lines, &boxes, &[Shape::Other; 2]);
    assert_eq!(plans.iter().map(|p| p.number).collect::<Vec<_>>(), [3, 5]);
    let before = v.clone();
    let shapes = [Shape::Stroke, Shape::Patch];
    assert!(assignments(&v, &lines, &boxes, &shapes).is_empty());
    check(&mut v, &lines, &boxes, &shapes);
    assert_eq!(v, before);
}

#[test]
fn fs_vision_036_columns_and_continuations() {
    let mut v = unanswered(&[8, 24], "阅读理解");
    let left = row([20, 200, 330, 240], "8. Why did the bell ring?");
    let right = [350, 200, 520, 240];
    let boxes = [[375, 202, 411, 240]];
    let lines = [left.clone(), row(right, "and continued past the river")];
    assert!(assignments(&v, &lines, &boxes, &[Shape::Other]).is_empty());
    let lines = [left, row(right, "24. When was it delivered?")];
    check(&mut v, &lines, &boxes, &[Shape::Other]);
    assert_eq!(item(&v, 0, 24)["mark"], "错");
    assert_eq!(item(&v, 0, 8)["mark"], "未批改");
}

#[test]
fn fs_vision_036_red_annotations() {
    let v = unanswered(&[7], "阅读理解");
    let lines = [row([30, 200, 320, 240], "7. Who found the key?")];
    let notes = [
        [329, 203, 352, 238],
        [363, 202, 385, 236],
        [397, 205, 420, 237],
    ];
    for b in notes {
        assert_eq!(assignments(&v, &lines, &[b], &[Shape::Other]).len(), 1);
    }
    assert!(assignments(&v, &lines, &notes, &[Shape::Other; 3]).is_empty());
}

#[test]
fn fs_vision_036_oversized_marks() {
    let mut v = unanswered(&[7], "阅读理解");
    let lines = [row([30, 200, 320, 240], "7. Who found the key?")];
    for b in [[331, 158, 425, 280], [325, 205, 441, 226]] {
        assert!(assignments(&v, &lines, &[b], &[Shape::Other]).is_empty());
    }
    // Even touching fragments of a large pen mark can be an ordinary check.
    // The bounds alone cannot overturn the existing grade for this same row.
    extend(at_mut(&mut v, (0, 0)), &json!({"mark":"对","ids":[1,2,3]}));
    let before = v.clone();
    check(
        &mut v,
        &lines,
        &[
            [312, 185, 378, 251],
            [351, 229, 370, 253],
            [355, 259, 368, 272],
        ],
        &[Shape::Other; 3],
    );
    assert_eq!(v, before);
}

#[test]
fn fs_vision_036_previous_option_or_body_line() {
    let v = unanswered(&[7], "阅读理解");
    let stem = row([30, 100, 340, 140], "7. Which map was missing?");
    let boxes = [[255, 79, 293, 127]];
    assert_eq!(
        assignments(&v, std::slice::from_ref(&stem), &boxes, &[Shape::Other]).len(),
        1
    );
    for text in ["C. Along the coast", "workers traced the coast"] {
        let lines = [stem.clone(), row([60, 76, 345, 113], text)];
        assert!(assignments(&v, &lines, &boxes, &[Shape::Other]).is_empty());
    }
}

#[test]
fn fs_vision_037_between_columns_or_rows() {
    let v = unanswered(&[21, 22, 23], "完形填空");
    let mut lines = Vec::new();
    for (n, y) in [(21, 100), (22, 140), (23, 180)] {
        lines.push(row([100, y, 225, y + 40], &format!("{n}. A. willow")));
        lines.push(row([300, y, 360, y + 40], ". cedar"));
        lines.push(row([500, y, 570, y + 40], "C. maple"));
        lines.push(row([700, y, 775, y + 40], "D. oak"));
    }
    assert_eq!(
        assignments(&v, &lines, &[[98, 141, 130, 178]], &[Shape::Other]).len(),
        1
    );
    for b in [
        [375, 141, 410, 178],
        [98, 159, 130, 195],
        [98, 104, 160, 217],
    ] {
        assert!(assignments(&v, &lines, &[b], &[Shape::Other]).is_empty());
    }
}

#[test]
fn fs_vision_036_repeated_passages_and_a_displaced_option_mark() {
    let mut v = unanswered(&[5, 6], "阅读理解");
    let duplicate = unanswered(&[6], "阅读理解");
    v["materials"]
        .as_array_mut()
        .unwrap()
        .push(duplicate["materials"][0].clone());
    extend(at_mut(&mut v, (0, 0)), &json!({"mark":"错","ids":[1]}));
    let before = v.clone();
    let mut lines = vec![
        row([30, 100, 350, 140], "5. Why did the boat stop?"),
        row([30, 180, 285, 220], "6. Who repaired the engine?"),
        row([325, 193, 590, 233], "B. The apprentice"),
        row([30, 600, 390, 640], "6. When did the sun rise?"),
    ];
    let boxes = [[315, 187, 348, 238]];
    check(&mut v, &lines, &boxes, &[Shape::Other]);
    assert_eq!(item(&v, 0, 5)["mark"], "未批改");
    assert_eq!(item(&v, 0, 5)["ids"], json!([]));
    for m in 0..2 {
        assert_eq!(item(&v, m, 6), item(&before, m, 6));
    }
    lines.push(row([320, 162, 600, 200], "D. The engineer"));
    v = before.clone();
    check(&mut v, &lines, &boxes, &[Shape::Other]);
    assert_eq!(v, before);
}

#[test]
fn fs_vision_083_joined_marks_belong_to_the_rows_they_cross() {
    // Rows 22 to 26, 40 px apart; the number of row 21 was not read.
    let lines: Vec<_> = (22..27)
        .flat_map(|n| {
            let y = 100 + 40 * (n - 22);
            [
                row([70, y, 270, y + 36], &format!("{n}. A. alpha")),
                row([350, y, 480, y + 36], "B. beta"),
                row([580, y, 710, y + 36], "C. gamma"),
            ]
        })
        .collect();
    let page = |strokes: &[BoxRect]| {
        let mut mask = GrayImage::new(800, 400);
        for &[x, y, r, b] in strokes {
            for (x, y) in (y..b).flat_map(|y| (x..r).map(move |x| (x, y))) {
                mask[(x as u32, y as u32)][0] = 255;
            }
        }
        mask
    };
    let record = |claim: i32| {
        let items: Vec<_> = (21..27)
            .map(|n| {
                if n == claim {
                    json!({"number":n.to_string(),"student":"P","mark":"错","correction":"D","ids":[1]})
                } else {
                    json!({"number":n.to_string(),"student":"C","mark":"未批改","correction":"","ids":[]})
                }
            })
            .collect();
        json!({"materials":[{"type":"完形填空","items":items}],"red_marks":1,"cloze_margin_checked":1})
    };
    let run = |v: &mut Value, b: BoxRect, mask: &GrayImage| {
        spans::apply(v, &lines, &[b], &[Shape::Other], mask)
    };
    // A letter beside 22 touches the strike and letter beside 23.
    let joined = [60, 106, 140, 170];
    let mask = page(&[[60, 106, 80, 138], [80, 136, 140, 170]]);
    let mut v = record(21);
    run(&mut v, joined, &mask);
    let stray = item(&v, 0, 21);
    assert_eq!(stray["mark"], "未批改");
    assert_eq!(stray["correction"], "");
    assert_eq!(stray["ids"], json!([]));
    for n in [22, 23] {
        let r = item(&v, 0, n);
        assert_eq!(r["mark"], "错");
        assert_eq!(r["correction"], "");
        assert_eq!(r["correction_unclear"], true);
        assert_eq!(r["ids"], json!([1]));
    }
    assert_eq!(item(&v, 0, 24)["mark"], "未批改");
    assert!(v.get("cloze_margin_checked").is_none());
    let once = v.clone();
    run(&mut v, joined, &mask);
    assert_eq!(v, once);

    // A grade already on a crossed row is not contradicted by the ink.
    let mut v = record(23);
    let before = v.clone();
    run(&mut v, joined, &mask);
    assert_eq!(v, before);
    // Independently verified grades and ticks stay.
    for (key, value) in [("paired_mark_verified", json!(true)), ("mark", json!("对"))] {
        let mut v = record(21);
        v["materials"][0]["items"][0][key] = value;
        let before = v.clone();
        run(&mut v, joined, &mask);
        assert_eq!(v, before);
    }
    // A mark that only just enters the next row does not cross both.
    let single = [60, 106, 140, 150];
    let mut v = record(21);
    let before = v.clone();
    run(&mut v, single, &page(&[[60, 106, 140, 150]]));
    assert_eq!(v, before);
}

#[test]
fn fs_vision_084_a_corrected_question_the_reader_left_out_is_listed() {
    let lines = [
        row([100, 100, 520, 130], "28. How has the tool changed the rules?"),
        row([130, 140, 460, 170], "A. It creates more value easily."),
        row([100, 300, 540, 330], "29. What influence does it have on hunting?"),
        row([130, 340, 460, 370], "A. It reduces basic tasks."),
        row([130, 380, 460, 410], "B. It makes skills a must."),
        row([100, 600, 540, 630], "3. He ____ (go) home. What a day!"),
    ];
    let beside = |y: i32| [560, y, 585, y + 28];
    let run = |v: &mut Value, b: BoxRect, shape: Shape| omitted::apply(v, &lines, &[b], &[shape]);
    let page = json!({"red_marks":1,"margin_ink_checked":1,"materials":[
        {"type":"七选五","items":[{"number":"38","student":"B","mark":"未批改","correction":"","ids":[]}]}]});

    let mut v = page.clone();
    run(&mut v, beside(300), Shape::Other);
    let added = &v["materials"][1];
    assert_eq!(added["type"], "阅读理解");
    let r = item(&v, 1, 29);
    assert_eq!((&r["mark"], &r["correction"], &r["ids"]), (&json!("错"), &json!(""), &json!([1])));
    assert_eq!(r["correction_unclear"], true);
    assert!(v.get("margin_ink_checked").is_none());
    let once = v.clone();
    run(&mut v, beside(300), Shape::Other);
    assert_eq!(v, once);

    // A tick, a mark between two questions, and a question already listed stay as read.
    let mut listed = page.clone();
    listed["materials"][0]["items"][0]["number"] = "29".into();
    for (mut v, mark, shape) in [
        (page.clone(), beside(300), Shape::Tick(0., 0.)),
        (page.clone(), beside(220), Shape::Other),
        (listed, beside(300), Shape::Other),
        // A fill-in line has no printed options under it.
        (page.clone(), beside(600), Shape::Other),
    ] {
        let before = v.clone();
        run(&mut v, mark, shape);
        assert_eq!(v, before);
    }

    // A row missing from the page's only cloze table joins that table.
    let table: Vec<_> = (30..35)
        .flat_map(|n| {
            let y = 100 + 40 * (n - 30);
            [
                row([70, y, 270, y + 36], &format!("{n}. A. alpha")),
                row([350, y, 480, y + 36], "B. beta"),
                row([580, y, 710, y + 36], "C. gamma"),
            ]
        })
        .collect();
    let mut v = json!({"red_marks":1,"cloze_margin_checked":1,"materials":[{"type":"完形填空","items":[
        {"number":"30","student":"B","mark":"未批改","correction":"","ids":[]}]}]});
    omitted::apply(&mut v, &table, &[[60, 224, 90, 252]], &[Shape::Other]);
    assert_eq!(rows(&v["materials"]).len(), 1);
    assert_eq!(item(&v, 0, 33)["mark"], "错");
    assert!(v.get("cloze_margin_checked").is_none());
}
