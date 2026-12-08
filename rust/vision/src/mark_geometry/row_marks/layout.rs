use super::*;

static CELL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[B-D]\s*[.．、]\s*\S").unwrap());
static FIRST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d{1,2})\s*[.．、]?\s*A\s*[.．、]").unwrap());
static STEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[(（]?\s*(\d{1,2})\s*[.．、)）]\s*([A-Za-z].*)").unwrap());
static A_OPTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^A\s*[.．、]").unwrap());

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
    rect: BoxRect,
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

pub(super) fn owner(mark: BoxRect, lines: &[Line]) -> Option<Line> {
    let mut hits: Vec<_> = lines
        .iter()
        .filter_map(|line| {
            let b = line.rect;
            let dy = (middle(b) - middle(mark)).abs();
            let fits = match line.first_option_x {
                Some(x) => {
                    dy <= 0.5 * height(b) + 0.15 * height(mark) && mark[2] <= x + b[3] - b[1]
                }
                None => {
                    mark[0] >= b[0]
                        && dy <= 0.6 * height(b)
                        && f64::from(mark[3].min(b[3]) - mark[1].max(b[1]))
                            >= 0.5 * height(mark).min(height(b))
                }
            };
            fits.then_some((dy, *line))
        })
        .collect();
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    let &(distance, best) = hits.first()?;
    (!hits.iter().any(|(d, line)| {
        (line.number != best.number || line.kind != best.kind) && d - distance < 0.2 * height(mark)
    }))
    .then_some(best)
}
