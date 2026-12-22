//! Timezone-aware Arabic natural-language time expression parser (PRD Appendix A.2).
//!
//! Produces a UTC instant plus optional RFC 5545 RRULE using IANA timezone names
//! via `jiff`, never fixed hour offsets, so daylight-saving transitions remain exact.

use arabic_text::normalize_digits;
use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TimeParseError {
    #[error("invalid IANA timezone '{0}'")]
    InvalidTimezone(String),
    #[error("could not parse Arabic time expression: '{0}'")]
    Unrecognized(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSchedule {
    pub due_at_utc: Timestamp,
    pub timezone: String,
    pub rrule: Option<String>,
}

/// Parses Arabic reminder phrases relative to `now_utc` in the given IANA `timezone_name`.
pub fn parse_arabic_time(
    input: &str,
    now_utc: Timestamp,
    timezone_name: &str,
) -> Result<ParsedSchedule, TimeParseError> {
    let tz = TimeZone::get(timezone_name)
        .map_err(|_| TimeParseError::InvalidTimezone(timezone_name.to_owned()))?;
    let local_now = now_utc.to_zoned(tz.clone());
    let cleaned = normalize_digits(input).trim().to_owned();

    // 1. "بعد نص ساعة" / "بعد نصف ساعة"
    if cleaned.contains("بعد نص ساعة") || cleaned.contains("بعد نصف ساعة") {
        let due = now_utc
            .checked_add(30.minutes())
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        return Ok(ParsedSchedule {
            due_at_utc: due,
            timezone: timezone_name.to_owned(),
            rrule: None,
        });
    }

    // 2. "بعد ساعة"
    if cleaned.contains("بعد ساعة") || cleaned.contains("بعد ساعه") {
        let due = now_utc
            .checked_add(1.hour())
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        return Ok(ParsedSchedule {
            due_at_utc: due,
            timezone: timezone_name.to_owned(),
            rrule: None,
        });
    }

    // 3. "بعد <N> أيام" / "بعد <N> ايام" / "بعد <N> يوم"
    if let Some(days) = extract_number_between(&cleaned, "بعد", &["أيام", "ايام", "يوم"])
    {
        let target_date = local_now
            .date()
            .checked_add(days.days())
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let due = target_date
            .to_datetime(local_now.time())
            .to_zoned(tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?
            .timestamp();
        return Ok(ParsedSchedule {
            due_at_utc: due,
            timezone: timezone_name.to_owned(),
            rrule: None,
        });
    }

    // 4. "بكرة الصبح الساعة <H>" (tomorrow morning at hour H, default 09:00)
    if cleaned.contains("بكرة") || cleaned.contains("بكره") || cleaned.contains("غدا") {
        let hour =
            extract_hour(&cleaned).unwrap_or(if cleaned.contains("الصبح") { 8 } else { 9 });
        let tomorrow = local_now
            .date()
            .tomorrow()
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let time = Time::constant(hour, 0, 0, 0);
        let due = tomorrow
            .to_datetime(time)
            .to_zoned(tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?
            .timestamp();
        return Ok(ParsedSchedule {
            due_at_utc: due,
            timezone: timezone_name.to_owned(),
            rrule: None,
        });
    }

    // 5. "كل جمعة العصر" -> next Friday 16:00 local time with weekly RRULE
    if cleaned.contains("كل جمعة") || cleaned.contains("كل جمعه") {
        let hour = extract_hour(&cleaned).unwrap_or(if cleaned.contains("العصر") {
            16
        } else {
            9
        });
        let target_date = next_weekday_on_or_after(local_now.date(), Weekday::Friday);
        let time = Time::constant(hour, 0, 0, 0);
        let mut due_zoned = target_date
            .to_datetime(time)
            .to_zoned(tz.clone())
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        if due_zoned.timestamp() <= now_utc {
            let next_week = target_date
                .checked_add(7.days())
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            due_zoned = next_week
                .to_datetime(time)
                .to_zoned(tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        }
        return Ok(ParsedSchedule {
            due_at_utc: due_zoned.timestamp(),
            timezone: timezone_name.to_owned(),
            rrule: Some("FREQ=WEEKLY;BYDAY=FR".to_owned()),
        });
    }

    // 6. "آخر الشهر" / "اخر الشهر" -> last day of current (or next) month at 09:00 local time
    if cleaned.contains("آخر الشهر") || cleaned.contains("اخر الشهر") {
        let hour = extract_hour(&cleaned).unwrap_or(9);
        let time = Time::constant(hour, 0, 0, 0);
        let last_day = last_day_of_month(local_now.date());
        let mut candidate = last_day
            .to_datetime(time)
            .to_zoned(tz.clone())
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        if candidate.timestamp() <= now_utc {
            let first_next = local_now
                .date()
                .first_of_month()
                .checked_add(1.month())
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            let next_last = last_day_of_month(first_next);
            candidate = next_last
                .to_datetime(time)
                .to_zoned(tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        }
        return Ok(ParsedSchedule {
            due_at_utc: candidate.timestamp(),
            timezone: timezone_name.to_owned(),
            rrule: None,
        });
    }

    Err(TimeParseError::Unrecognized(input.to_owned()))
}

fn extract_number_between(text: &str, start_kw: &str, end_kws: &[&str]) -> Option<i64> {
    let after = text.split(start_kw).nth(1)?;
    let num_token = after
        .split_whitespace()
        .find(|tok| tok.bytes().all(|b| b.is_ascii_digit()))?;
    let val = num_token.parse::<i64>().ok()?;
    if end_kws.iter().any(|kw| after.contains(kw)) {
        Some(val)
    } else {
        None
    }
}

fn extract_hour(text: &str) -> Option<i8> {
    let after = text
        .split("الساعة")
        .nth(1)
        .or_else(|| text.split("الساعه").nth(1))?;
    let num_token = after
        .split_whitespace()
        .find(|tok| tok.bytes().all(|b| b.is_ascii_digit()))?;
    let hour = num_token.parse::<i8>().ok()?;
    if (0..=23).contains(&hour) {
        Some(hour)
    } else {
        None
    }
}

fn next_weekday_on_or_after(date: Date, target: Weekday) -> Date {
    let current = date.weekday().to_monday_zero_offset();
    let wanted = target.to_monday_zero_offset();
    let delta = (7 + wanted - current) % 7;
    date.checked_add(i64::from(delta).days()).unwrap_or(date)
}

fn last_day_of_month(date: Date) -> Date {
    date.last_of_month()
}
