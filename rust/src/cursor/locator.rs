//! Turn the chat's time labels into dates for the rows below them.
use super::fingerprint::string;
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static DATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(\d{4})年)?(\d{1,2})月(\d{1,2})日(\d{1,2})[:：](\d{2})$").unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(今天|昨天|前天|星期[一二三四五六日天])?(\d{1,2})[:：](\d{2})$").unwrap()
});

fn date_time(text: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    let full = text.replacen(' ', "T", 1);
    if let Ok(d) = DateTime::parse_from_rfc3339(&full) {
        return Some((d, true));
    }
    if let Ok(d) = DateTime::parse_from_str(&full, "%Y-%m-%dT%H:%M%:z") {
        return Some((d, true));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(&full, format) {
            return Some((
                FixedOffset::east_opt(0)?.from_local_datetime(&d).single()?,
                false,
            ));
        }
    }
    None
}

fn iso(dt: &DateTime<FixedOffset>, aware: bool, minutes: bool) -> String {
    let mut out = dt
        .format(if minutes {
            "%Y-%m-%dT%H:%M"
        } else {
            "%Y-%m-%dT%H:%M:%S"
        })
        .to_string();
    if aware {
        out.push_str(&dt.format("%:z").to_string());
    }
    out
}

fn clock(label: &str, observed: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    let (seen, aware) = date_time(observed)?;
    let text: String = label
        .chars()
        .filter(|c| !c.is_whitespace() && !('\u{1c}'..='\u{1f}').contains(c))
        .collect();
    if let Some(m) = DATED.captures(&text) {
        let month: u32 = m[2].parse().ok()?;
        let year = m.get(1).map_or_else(
            || Some(seen.year() - i32::from(month > seen.month())),
            |s| s.as_str().parse().ok(),
        )?;
        let date = NaiveDate::from_ymd_opt(year, month, m[3].parse().ok()?)?;
        return Some((
            seen.offset()
                .from_local_datetime(&date.and_hms_opt(
                    m[4].parse().ok()?,
                    m[5].parse().ok()?,
                    0,
                )?)
                .single()?,
            aware,
        ));
    }
    let m = RELATIVE.captures(&text)?;
    let day = m.get(1).map_or("", |v| v.as_str());
    let days: i64 = if let Some(name) = day.strip_prefix("星期") {
        let weekday = "一二三四五六日"
            .chars()
            .position(|c| c.to_string() == name.replace('天', "日"))? as i64;
        (i64::from(seen.weekday().num_days_from_monday()) - weekday).rem_euclid(7)
    } else {
        match day {
            "昨天" => 1,
            "前天" => 2,
            _ => 0,
        }
    };
    let d = (seen.date_naive() - Duration::days(days)).and_hms_opt(
        m[2].parse().ok()?,
        m[3].parse().ok()?,
        0,
    )?;
    let mut out = seen.offset().from_local_datetime(&d).single()?;
    if day.is_empty() && aware && out > seen + Duration::minutes(5) {
        out -= Duration::days(1);
    }
    Some((out, aware))
}

pub fn clock_time(label: &str, observed: &str) -> Option<String> {
    clock(label, observed).map(|(d, a)| iso(&d, a, false))
}

fn center_clock(o: &Value, now: &str) -> Option<(DateTime<FixedOffset>, bool)> {
    if let Some(s) = o["clock"].as_str().filter(|s| !s.is_empty()) {
        date_time(s)
    } else {
        clock(string(o, "text"), now)
    }
}

pub fn annotate_clocks(view: &mut [Value], observed: &str) {
    let mut current = Value::Null;
    for row in view {
        if row["side"] == "center" {
            if let Some((dt, a)) = center_clock(row, observed) {
                current = iso(&dt, a, true).into();
                row["clock"] = current.clone();
            }
        } else if row["clock"].as_str().is_none_or(str::is_empty) {
            row["clock"] = current.clone();
        }
    }
}
