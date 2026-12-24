use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};

pub(crate) const EXAMPLES: &str = "Try yesterday, 3 days ago or 2026-12-24, or nothing for now";

pub(crate) fn parse(text: &str, today: Date, zone: &TimeZone) -> Result<Option<i64>, &'static str> {
    let text = text.trim().to_ascii_lowercase();
    let day = match text.as_str() {
        "" | "now" | "*" => return Ok(None),
        "today" => Some(today),
        "yesterday" => today.yesterday().ok(),
        written => ago(written, today).or_else(|| exact(written)),
    };
    day.and_then(|day| day.tomorrow().ok())
        .and_then(|next| next.to_zoned_datetime(zone.clone()).ok())
        .map(|midnight| Some(midnight.timestamp().as_millisecond() - 1))
        .ok_or(EXAMPLES)
}

fn exact(text: &str) -> Option<Date> {
    let shaped = text.len() == 10
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    shaped.then(|| text.parse().ok()).flatten()
}

fn ago(text: &str, today: Date) -> Option<Date> {
    let words: Vec<_> = text.split_whitespace().collect();
    let (count, unit) = match words.as_slice() {
        [count, unit, "ago"] => (*count, *unit),
        [short] => short.split_at_checked(short.len().checked_sub(1)?)?,
        _ => return None,
    };
    let count: i64 = count.parse().ok().filter(|n| (0..=10_000).contains(n))?;
    let span = match unit {
        "d" | "day" | "days" => Span::new().try_days(count),
        "w" | "week" | "weeks" => Span::new().try_weeks(count),
        "month" | "months" => Span::new().try_months(count),
        _ => return None,
    };
    today.checked_sub(span.ok()?).ok()
}

pub(crate) fn show(ms: i64, zone: &TimeZone) -> String {
    let Ok(at) = Timestamp::from_millisecond(ms) else {
        return "an unknown date".to_owned();
    };
    let local = at.to_zoned_datetime(zone.clone());
    let time = local.time();
    let whole = (time.hour(), time.minute()) == (0, 0)
        || (time.hour(), time.minute(), time.second()) == (23, 59, 59);
    let date = local.date();
    if whole {
        date.to_string()
    } else {
        format!("{date} {:02}:{:02}", time.hour(), time.minute())
    }
}

pub(crate) fn zone() -> TimeZone {
    TimeZone::system()
}

pub(crate) fn today(zone: &TimeZone) -> Date {
    Timestamp::now().to_zoned_datetime(zone.clone()).date()
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn read(text: &str, zone: &TimeZone) -> Result<Option<String>, &'static str> {
        let today = Date::constant(2026, 3, 31);
        Ok(parse(text, today, zone)?.map(|ms| show(ms, zone)))
    }

    #[test]
    fn typed_dates_are_read_strictly() -> TestResult {
        let zone = TimeZone::UTC;
        for empty in ["", "  ", "now", "NOW", "*"] {
            assert_eq!(read(empty, &zone)?, None, "{empty}");
        }
        for (typed, date) in [
            ("today", "2026-03-31"),
            ("Yesterday", "2026-03-30"),
            ("3 days ago", "2026-03-28"),
            ("3d", "2026-03-28"),
            ("2w", "2026-03-17"),
            ("1 month ago", "2026-02-28"),
            ("2024-02-29", "2024-02-29"),
        ] {
            assert_eq!(read(typed, &zone)?.as_deref(), Some(date), "{typed}");
        }
        for wrong in [
            "yesterdy",
            "3",
            "3 days",
            "-1d",
            "99999999d",
            "2026-02-29",
            "2026-13-01",
            "20260301",
            "2026-03-01T10",
            "é",
        ] {
            assert!(read(wrong, &zone).is_err(), "{wrong}");
        }
        Ok(())
    }

    #[test]
    fn a_day_ends_at_local_midnight_even_when_clocks_move() -> TestResult {
        let zone = TimeZone::get("Europe/London")?;
        let today = Date::constant(2026, 4, 2);
        let end = |text| parse(text, today, &zone);
        let spring = end("2026-03-29")?.zip(end("2026-03-28")?);
        assert_eq!(spring.map(|(a, b)| a - b), Some(23 * 3_600_000));
        let autumn = end("2025-10-26")?.zip(end("2025-10-25")?);
        assert_eq!(autumn.map(|(a, b)| a - b), Some(25 * 3_600_000));
        assert_eq!(
            end("2026-03-29")?.map(|ms| show(ms, &zone)).as_deref(),
            Some("2026-03-29")
        );
        Ok(())
    }
}
