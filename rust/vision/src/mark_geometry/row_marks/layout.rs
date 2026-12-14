use super::*;

static CELL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[B-D]\s*[.．、]\s*\S").unwrap());
static FIRST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d{1,2})\s*[.．、]?\s*A\s*[.．、]").unwrap());
static STEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[(（]?\s*(\d{1,2})\s*[.．、)）]\s*([A-Za-z].*)").unwrap());
static A_OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^A\s*[.．、]").unwrap());
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:what|which|how|why|who(?:se|m)?|where|when|according)\b|[?？]|_{2,}")
        .unwrap()
});

fn middle(b: BoxRect) -> f64 {
    f64::from(b[1] + b[3]) / 2.0
}
fn height(b: BoxRect) -> f64 {
    f64::from(b[3] - b[1])
}
fn same_row(a: BoxRect, b: BoxRect) -> bool {
    (middle(a) - middle(b)).abs() < 0.45 * height(a).min(height(b))
}

struct TableRow {
    left: BoxRect,
    number: Option<i32>,
    first_option_x: Option<i32>,
}

fn table_rows(readings: &[Row]) -> Vec<TableRow> {
    let mut cells: Vec<_> = readings
        .iter()
        .filter(|(_, s, score)| *score >= 0.6 && CELL.is_match(s.trim_start()))
        .collect();
    cells.sort_by(|a, b| middle(a.0).total_cmp(&middle(b.0)));
    let mut table = Vec::new();
    while let Some(first) = cells.first() {
        let len = cells
            .iter()
            .take_while(|c| same_row(first.0, c.0))
            .count()
            .max(1);
        let band = &cells[..len];
        let x = band.iter().map(|c| c.0[0]).min().unwrap();
        let distinct: HashSet<_> = band
            .iter()
            .map(|c| c.1.trim_start().as_bytes()[0])
            .collect();
        let left = readings
            .iter()
            .filter(|(b, s, _)| {
                b[2] <= x
                    && same_row(*b, first.0)
                    && s.bytes().filter(u8::is_ascii_alphabetic).take(3).count() == 3
            })
            .min_by_key(|r| r.0[0]);
        if let Some((b, s, _)) = left {
            table.push(TableRow {
                left: *b,
                number: FIRST.captures(s).and_then(|c| c[1].parse().ok()),
                first_option_x: (distinct.len() >= 2 && distinct.len() == band.len()).then_some(x),
            });
        }
        cells.drain(..len);
    }
    // A legible numbered A cell also anchors the pitch when B/C/D were missed.
    for (b, s, _) in readings {
        if let Some(number) = FIRST.captures(s).and_then(|c| c[1].parse().ok())
            && !table.iter().any(|r| same_row(r.left, *b))
        {
            table.push(TableRow {
                left: *b,
                number: Some(number),
                first_option_x: None,
            });
        }
    }
    table.sort_by(|a, b| middle(a.left).total_cmp(&middle(b.left)));
    table
}

#[derive(Clone, Copy)]
pub(super) struct Line {
    pub number: i32,
    pub kind: Kind,
    pub(super) rect: BoxRect,
    first_option_x: Option<i32>,
}

fn infer(grid: &[TableRow], lines: &mut Vec<Line>) {
    let anchors: Vec<_> = grid
        .iter()
        .filter_map(|r| Some((middle(r.left), r.number?)))
        .collect();
    if anchors.len() < 2 {
        return;
    }
    let mut gaps: Vec<_> = grid
        .windows(2)
        .map(|p| middle(p[1].left) - middle(p[0].left))
        .collect();
    let step = percentile(&mut gaps, 0.5);
    if step <= 0.0 {
        return;
    }
    for row in grid {
        let Some(x) = row.first_option_x else {
            continue;
        };
        let mut votes = BTreeMap::new();
        for &(y, n) in &anchors {
            let estimate = f64::from(n) + (middle(row.left) - y) / step;
            if (estimate - estimate.round()).abs() <= 0.3 {
                *votes.entry(estimate.round() as i32).or_insert(0usize) += 1;
            }
        }
        // A readable number is sufficient unless the other anchors contradict it.
        // Fractional estimates outside the tolerance give no evidence either way.
        if let Some((&number, &count)) = votes.iter().max_by_key(|(_, count)| *count)
            && count * 2 > votes.values().sum::<usize>()
            && (1..100).contains(&number)
            && row.number.is_none_or(|n| n == number)
        {
            lines.push(Line {
                number,
                kind: Kind::Cloze,
                rect: row.left,
                first_option_x: Some(x),
            });
        }
    }
}

pub(super) fn lines(readings: &[Row]) -> Vec<Line> {
    let table = table_rows(readings);
    let mut lines = Vec::new();
    // Separate tables across a break in vertical layout or a change of column.
    for grid in table.chunk_by(|a, b| {
        let h = height(a.left).max(height(b.left));
        middle(b.left) - middle(a.left) <= 3.0 * h
            && f64::from((a.left[0] - b.left[0]).abs()) <= 2.5 * h
    }) {
        infer(grid, &mut lines);
    }
    for (b, s, _) in readings {
        if let Some(c) = STEM.captures(s)
            && !A_OPTION.is_match(&c[2])
            && QUESTION.is_match(&c[2])
            && !table.iter().any(|r| {
                r.first_option_x.is_some()
                    && (f64::from(r.left[1])..=f64::from(r.left[3])).contains(&middle(*b))
            })
            && let Ok(number) = c[1].parse()
        {
            lines.push(Line {
                number,
                kind: Kind::Reading,
                rect: *b,
                first_option_x: None,
            });
        }
    }
    lines
}

fn overlap(a: BoxRect, b: BoxRect) -> f64 {
    f64::from((a[3].min(b[3]) - a[1].max(b[1])).max(0))
}

// OCR sometimes segments just the handwritten choices on the end of the stem.
fn choice_glyphs(s: &str) -> bool {
    let s = s.trim();
    (1..=4).contains(&s.len()) && s.bytes().all(|c| b"ABCDGX".contains(&c))
}

pub(super) fn answer_letter(mark: BoxRect, readings: &[Row]) -> bool {
    readings.iter().any(|(b, s, score)| {
        *score >= 0.8
            && choice_glyphs(s)
            && s.bytes().any(|c| b"ABCD".contains(&c))
            && (b[0]..b[2]).contains(&((mark[0] + mark[2]) / 2))
            && overlap(*b, mark) >= 0.65 * height(*b).min(height(mark))
    })
}

pub(super) fn compact_margin(mark: BoxRect, line: Line) -> bool {
    let h = height(line.rect);
    let w = f64::from(mark[2] - mark[0]);
    line.kind == Kind::Reading
        && (0.0..h).contains(&f64::from(mark[0] - line.rect[2]))
        && height(mark) <= 1.5 * h
        && (0.65..=1.5).contains(&(w / height(mark)))
}

fn competes(mark: BoxRect, stem: BoxRect, readings: &[Row]) -> bool {
    let on_stem = overlap(mark, stem);
    readings.iter().any(|(b, s, score)| {
        if *b == stem || *score < 0.8 || choice_glyphs(s) || b[0] >= mark[2] {
            return false;
        }
        let shared = overlap(mark, *b);
        if b[0] < stem[0]
            && STEM.is_match(s)
            && (middle(*b) - middle(stem)).abs() < 0.45 * height(*b).min(height(stem))
        {
            // The earlier column's OCR box can extend into this column.
            return false;
        }
        // Another column/continuation begins beyond the stem and before the mark.
        let between = b[0] >= stem[2]
            && b[0] <= mark[0]
            && (middle(*b) - middle(stem)).abs() < 0.5 * height(stem).min(height(*b))
            && (middle(*b) - middle(mark)).abs() <= (middle(stem) - middle(mark)).abs();
        shared > 0.0 && (between || b[2] > mark[0] && shared >= on_stem)
    })
}

fn letter_size(mark: BoxRect, line_height: f64) -> bool {
    let h = height(mark);
    (0.3 * line_height..=2.4 * line_height).contains(&h)
        && (0.45 * h..=2.4 * h).contains(&f64::from(mark[2] - mark[0]))
}

pub(super) fn owner(mark: BoxRect, lines: &[Line], readings: &[Row]) -> Option<Line> {
    let mut hits: Vec<_> = lines
        .iter()
        .filter_map(|line| {
            let b = line.rect;
            let h = height(b);
            let mh = height(mark);
            if !letter_size(mark, h) {
                return None;
            }
            let dy = (middle(b) - middle(mark)).abs();
            let fits = match line.first_option_x {
                Some(x) => {
                    dy <= 0.35 * h
                        && mh <= 2.0 * h
                        && mark[2] <= x
                        && f64::from((mark[0] - b[0]).abs()) <= 1.5 * h
                }
                None => {
                    mark[0] >= b[0]
                        && f64::from(mark[0] - b[2]) <= 3.0 * h
                        && dy <= 0.6 * height(b)
                        && overlap(mark, b) >= 0.65 * mh.min(h)
                        && !competes(mark, b, readings)
                }
            };
            fits.then_some((dy, *line))
        })
        .collect();
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    let &(distance, best) = hits.first()?;
    if best.kind == Kind::Cloze
        && lines.iter().any(|l| {
            l.kind == Kind::Cloze
                && l.number != best.number
                && f64::from((l.rect[0] - best.rect[0]).abs()) <= 2.5 * height(best.rect)
                && (middle(l.rect) - middle(mark)).abs() - distance < 0.2 * height(mark)
        })
    {
        return None;
    }
    (!hits.iter().any(|(d, line)| {
        (line.number != best.number || line.kind != best.kind) && d - distance < 0.2 * height(mark)
    }))
    .then_some(best)
}

// Repeated passages can make the recipient ambiguous even when a claim on
// the preceding question is demonstrably wrong. Use only the claimed stroke:
// it must be on the next question's option, past the preceding options.
pub(super) fn on_next_option(
    mark: BoxRect,
    group: BoxRect,
    source: i32,
    lines: &[Line],
    readings: &[Row],
) -> bool {
    let mut stems = lines
        .iter()
        .filter(|l| l.kind == Kind::Reading && l.number == source);
    let Some(previous) = stems.next() else {
        return false;
    };
    if stems.next().is_some() {
        return false;
    }
    let following: Vec<_> = lines
        .iter()
        .filter(|l| l.kind == Kind::Reading && l.number == source + 1)
        .collect();
    if following.len() < 2 {
        return false;
    }
    following.iter().any(|l| {
        let stem = l.rect;
        let h = height(stem);
        let cy = middle(mark);
        let cx = (mark[0] + mark[2]) / 2;
        if !letter_size(group, h)
            || (stem[0] - previous.rect[0]).abs() as f64 > h
            || !(0.0..=4.0 * h).contains(&f64::from(stem[1] - previous.rect[3]))
            || mark[1] <= previous.rect[3]
            || !(0.0..=h).contains(&(cy - middle(stem)))
            || height(mark) > 2.0 * h
            || f64::from(mark[2] - mark[0]) > 2.0 * h
            || !(0.0..=3.0 * h).contains(&f64::from(cx - stem[2]))
        {
            return false;
        }
        let near_label = |b: BoxRect| (cx - b[0]).abs() as f64 <= h;
        let options = || {
            readings
                .iter()
                .filter(|(_, s, score)| *score >= 0.8 && OPTION.is_match(s.trim_start()))
        };
        options().any(|(b, _, _)| {
            near_label(*b)
                && middle(*b) >= middle(stem)
                && overlap(mark, *b) >= 0.75 * h.min(height(mark))
        }) && !options()
            .any(|(b, _, _)| near_label(*b) && middle(*b) < middle(stem) && b[3] > mark[1])
    })
}
