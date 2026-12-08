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
    assert!(layout::owner(boxes[0], &layout::lines(&lines)).is_none());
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
