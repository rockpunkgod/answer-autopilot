use super::*;

fn row(b: BoxRect, text: &str) -> Row {
    (b, text.to_owned(), 0.99)
}

#[test]
fn fs_vision_064_edge_loop_needs_a_struck_answer_on_the_same_stem() {
    let mut page = RgbImage::from_pixel(500, 360, Rgb([255; 3]));
    let mut red = GrayImage::new(500, 360);
    let rows = [
        row([25, 110, 197, 142], "A. One word"),
        row([265, 110, 445, 142], "B. Some text"),
        row([32, 150, 186, 186], "obscured option"),
        row([265, 150, 478, 186], "D. The last"),
    ];
    let stems = [
        (8, [10, 60, 310, 100], true),
        (9, [10, 213, 320, 253], true),
    ];
    for (x, y, p) in red.enumerate_pixels_mut() {
        let (x, y) = (x as i32, y as i32);
        let d = (x - 25).pow(2) + (y - 168).pow(2);
        if (18 * 18..=22 * 22).contains(&d)
            || (332..369).contains(&x) && (x - y - 269).abs() < 3 && (63..100).contains(&y)
        {
            p[0] = 255
        }
        if ((x - 350).abs() < 5 && (65..97).contains(&y)) || d < 7 * 7 {
            page.put_pixel(x as u32, y as u32, Rgb([15; 3]));
        }
    }
    let ring = [3, 146, 48, 191];
    let strike = [332, 63, 369, 100];
    let mut regions = vec![strike, ring];
    assert_eq!(
        reading(&page, &red, &rows, &stems, &regions).unwrap(),
        BTreeSet::from([8])
    );
    assert!(
        reading(&page, &red, &rows, &stems, &[ring])
            .unwrap()
            .is_empty()
    );
    assert!(
        reading(&page, &red, &rows, &stems, &[strike])
            .unwrap()
            .is_empty()
    );
    regions[0] = [332, 217, 369, 254];
    assert!(
        reading(&page, &red, &rows, &stems, &regions)
            .unwrap()
            .is_empty()
    );
    let columns = [stems[0], (8, [248, 60, 370, 100], true)];
    assert!(
        reading(&page, &red, &rows, &columns, &[ring, strike])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn fs_vision_065_only_a_unique_number_run_and_two_word_readings_support_a_blank() {
    let printed = [
        row([0, 0, 400, 40], "A trip of 10 miles in 11 days."),
        row([0, 100, 400, 140], "56. _____ (start) tomorrow"),
        row([0, 160, 400, 200], "57 _____ (direct) purpose"),
        row([0, 220, 400, 260], "58. _____ read an example"),
    ];
    let blanks = grammar_blanks(&printed);
    assert_eq!(blanks.keys().copied().collect::<Vec<_>>(), [56, 57, 58]);
    let regions = [[44, 105, 110, 131], [44, 165, 119, 191], [32, 19, 114, 49]];
    let mask = GrayImage::from_pixel(500, 400, Luma([1]));
    let mut hits = 0;
    let numbers = grammar(&mask, &regions, &blanks, |_| {
        hits += 1;
        Ok(vec![("at".into(), 0.85), ("at".into(), 0.87)])
    })
    .unwrap();
    assert_eq!(numbers, BTreeSet::from([56, 57]));
    assert_eq!(hits, 2);
    for second in [("x", 0.99), ("at", 0.11)] {
        let filtered = grammar(&mask, &regions, &blanks, |_| {
            Ok(vec![("of".into(), 0.85), (second.0.into(), second.1)])
        })
        .unwrap();
        assert!(filtered.is_empty());
    }
    let mut swapped = printed.to_vec();
    swapped.push(printed[2].clone());
    assert!(grammar_blanks(&swapped).is_empty());
}

#[test]
fn fs_vision_066_gap_needs_ordered_bank_pair_of_readings_and_enclosing_blue_loop() {
    let number = [144, 143, 170, 168];
    let mut rows = vec![
        row([20, 10, 360, 32], "Opening sentence of the passage."),
        row([20, 43, 346, 63], "Second sentence of the passage."),
        row([20, 84, 362, 104], "Another sentence of the passage."),
        row(number, "4"),
        row([20, 225, 372, 246], "Closing sentence of the passage."),
    ];
    for (i, label) in ('A'..='G').enumerate() {
        let y = 295 + 30 * i as i32;
        rows.push(row(
            [42, y, 336, y + 25],
            &format!("{label}. A complete option"),
        ));
    }
    let bank = option_bank(&rows).unwrap();
    assert!(option_bank(&rows[..rows.len() - 1]).is_none());
    let blank = RgbImage::from_pixel(430, 530, Rgb([255; 3]));
    let mut circled = blank.clone();
    let red = GrayImage::from_fn(430, 530, |x, y| {
        let dist = (x as i32 - 196).pow(2) + (y as i32 - 154).pow(2);
        if (92 * 92..=98 * 98).contains(&dist) {
            circled.put_pixel(x, y, Rgb([12, 135, 243]));
        }
        Luma([u8::from((194..216).contains(&x) && (126..187).contains(&y))])
    });
    let region = [[194, 126, 216, 187]];
    let check = |image: &RgbImage, lines: &[Row], second: &str| {
        gap(image, &red, lines, &region, bank, |_| {
            Ok(vec![("D".into(), 0.98), (second.into(), 0.96)])
        })
        .unwrap()
    };
    assert_eq!(check(&circled, &rows, "D"), BTreeSet::from([4]));
    assert!(check(&blank, &rows, "D").is_empty());
    assert!(check(&circled, &rows, "C").is_empty());
    rows[4].0[2] = 130;
    assert!(check(&circled, &rows, "D").is_empty());
    rows[4].0[2] = 372;
    rows[3].1 = "41".to_owned();
    assert!(check(&circled, &rows, "D").is_empty());
    rows.push(row(number, "5"));
    rows.push(row(number, "4"));
    assert!(check(&circled, &rows, "D").is_empty());
}
