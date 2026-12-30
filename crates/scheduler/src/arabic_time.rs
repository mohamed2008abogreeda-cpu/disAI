//! Timezone-aware Arabic natural-language time expression parser (PRD Appendix A.2).
//!
//! Produces a UTC instant plus optional RFC 5545 RRULE using IANA timezone names
//! via `jiff`, never fixed hour offsets, so daylight-saving transitions remain exact.

use arabic_text::{normalize_digits, normalize_for_matching, remove_diacritics_and_tatweel};
use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_RELATIVE_DAYS: i64 = 365_000;
const MAX_RELATIVE_SECONDS: i64 = MAX_RELATIVE_DAYS * 86_400;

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

/// Internal parse result carrying the anchored local wall-clock date/time so
/// recurring `RRULE` rescheduling never drifts after a DST spring-forward gap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetailedSchedule {
    pub schedule: ParsedSchedule,
    pub anchor_date: Date,
    pub anchor_time: Time,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DurationUnit {
    Second,
    Minute,
    Hour,
    Day,
}

/// Parses Arabic reminder phrases relative to `now_utc` in the given IANA `timezone_name`.
pub fn parse_arabic_time(
    input: &str,
    now_utc: Timestamp,
    timezone_name: &str,
) -> Result<ParsedSchedule, TimeParseError> {
    parse_arabic_time_detailed(input, now_utc, timezone_name).map(|d| d.schedule)
}

pub(crate) fn parse_arabic_time_detailed(
    input: &str,
    now_utc: Timestamp,
    timezone_name: &str,
) -> Result<DetailedSchedule, TimeParseError> {
    let tz = TimeZone::get(timezone_name)
        .map_err(|_| TimeParseError::InvalidTimezone(timezone_name.to_owned()))?;
    let local_now = now_utc.to_zoned(tz.clone());
    let cleaned_owned = remove_diacritics_and_tatweel(&normalize_digits(input));
    let cleaned = cleaned_owned.trim();
    if cleaned.is_empty() {
        return Err(TimeParseError::Unrecognized(input.to_owned()));
    }

    // 1. "كل يوم [الساعة <H>] [الصبح|العصر|...]" -> daily at local wall-clock time
    if cleaned.contains("كل يوم") || cleaned.contains("يوميا") {
        let default_hour = default_hour_for_period(cleaned);
        let hour = extract_explicit_or_default_hour(cleaned, default_hour)
            .map_err(|()| TimeParseError::Unrecognized(input.to_owned()))?;
        let anchor_time =
            Time::new(hour, 0, 0, 0).map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let mut anchor_date = local_now.date();
        let mut due_zoned = resolve_local_datetime(anchor_date, anchor_time, &tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        if due_zoned.timestamp() <= now_utc {
            anchor_date = anchor_date
                .tomorrow()
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            due_zoned = resolve_local_datetime(anchor_date, anchor_time, &tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        }
        return Ok(DetailedSchedule {
            schedule: ParsedSchedule {
                due_at_utc: due_zoned.timestamp(),
                timezone: timezone_name.to_owned(),
                rrule: Some("FREQ=DAILY".to_owned()),
            },
            anchor_date,
            anchor_time,
        });
    }

    // 2. "بكرة [الصبح|العصر|...] [الساعة <H>]" -> tomorrow at local wall-clock time
    if cleaned.contains("بكرة") || cleaned.contains("بكره") || cleaned.contains("غدا") {
        let default_hour = default_hour_for_period(cleaned);
        let hour = extract_explicit_or_default_hour(cleaned, default_hour)
            .map_err(|()| TimeParseError::Unrecognized(input.to_owned()))?;
        let anchor_date = local_now
            .date()
            .tomorrow()
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let anchor_time =
            Time::new(hour, 0, 0, 0).map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let due_zoned = resolve_local_datetime(anchor_date, anchor_time, &tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        return Ok(DetailedSchedule {
            schedule: ParsedSchedule {
                due_at_utc: due_zoned.timestamp(),
                timezone: timezone_name.to_owned(),
                rrule: None,
            },
            anchor_date,
            anchor_time,
        });
    }

    // 3. "كل جمعة [الساعة <H>] [العصر|...]" -> next Friday local wall-clock time with weekly RRULE
    if cleaned.contains("كل جمعة") || cleaned.contains("كل جمعه") {
        let default_hour = default_hour_for_period(cleaned);
        let hour = extract_explicit_or_default_hour(cleaned, default_hour)
            .map_err(|()| TimeParseError::Unrecognized(input.to_owned()))?;
        let mut anchor_date = next_weekday_on_or_after(local_now.date(), Weekday::Friday);
        let anchor_time =
            Time::new(hour, 0, 0, 0).map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let mut due_zoned = resolve_local_datetime(anchor_date, anchor_time, &tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        if due_zoned.timestamp() <= now_utc {
            anchor_date = anchor_date
                .checked_add(span_days(7, input)?)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            due_zoned = resolve_local_datetime(anchor_date, anchor_time, &tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        }
        return Ok(DetailedSchedule {
            schedule: ParsedSchedule {
                due_at_utc: due_zoned.timestamp(),
                timezone: timezone_name.to_owned(),
                rrule: Some("FREQ=WEEKLY;BYDAY=FR".to_owned()),
            },
            anchor_date,
            anchor_time,
        });
    }

    // 4. "آخر الشهر" / "اخر الشهر" -> last day of current (or next) month at local wall-clock time
    if cleaned.contains("آخر الشهر") || cleaned.contains("اخر الشهر") {
        let default_hour = default_hour_for_period(cleaned);
        let hour = extract_explicit_or_default_hour(cleaned, default_hour)
            .map_err(|()| TimeParseError::Unrecognized(input.to_owned()))?;
        let anchor_time =
            Time::new(hour, 0, 0, 0).map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        let mut anchor_date = local_now.date().last_of_month();
        let mut candidate = resolve_local_datetime(anchor_date, anchor_time, &tz)
            .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        if candidate.timestamp() <= now_utc {
            let next_month_span = Span::new()
                .try_months(1)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            let first_next = local_now
                .date()
                .first_of_month()
                .checked_add(next_month_span)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            anchor_date = first_next.last_of_month();
            candidate = resolve_local_datetime(anchor_date, anchor_time, &tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
        }
        return Ok(DetailedSchedule {
            schedule: ParsedSchedule {
                due_at_utc: candidate.timestamp(),
                timezone: timezone_name.to_owned(),
                rrule: None,
            },
            anchor_date,
            anchor_time,
        });
    }

    // 5. Relative duration expressions after "بعد" (supports adjacent & compound units)
    if let Some(after_baad) = slice_after_word(cleaned, "بعد") {
        let (days, seconds) = parse_relative_duration(after_baad)
            .ok_or_else(|| TimeParseError::Unrecognized(input.to_owned()))?;
        if days > MAX_RELATIVE_DAYS || seconds > MAX_RELATIVE_SECONDS {
            return Err(TimeParseError::Unrecognized(input.to_owned()));
        }

        let due_utc = if days > 0 {
            let target_date = local_now
                .date()
                .checked_add(span_days(days, input)?)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?;
            let base_due = resolve_local_datetime(target_date, local_now.time(), &tz)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?
                .timestamp();
            if seconds > 0 {
                base_due
                    .checked_add(span_seconds(seconds, input)?)
                    .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?
            } else {
                base_due
            }
        } else {
            now_utc
                .checked_add(span_seconds(seconds, input)?)
                .map_err(|_| TimeParseError::Unrecognized(input.to_owned()))?
        };
        let due_local = due_utc.to_zoned(tz);
        return Ok(DetailedSchedule {
            schedule: ParsedSchedule {
                due_at_utc: due_utc,
                timezone: timezone_name.to_owned(),
                rrule: None,
            },
            anchor_date: due_local.date(),
            anchor_time: due_local.time(),
        });
    }

    Err(TimeParseError::Unrecognized(input.to_owned()))
}

/// Computes the next occurrence strictly after `after_utc` for a supported RFC 5545
/// RRULE, anchored to `(anchor_date, anchor_time)` in `timezone_name` so DST gaps and
/// folds are resolved deterministically without wall-clock drift.
pub fn next_rrule_occurrence(
    rrule: &str,
    anchor_date: Date,
    anchor_time: Time,
    timezone_name: &str,
    after_utc: Timestamp,
) -> Result<(Date, Timestamp), TimeParseError> {
    let tz = TimeZone::get(timezone_name)
        .map_err(|_| TimeParseError::InvalidTimezone(timezone_name.to_owned()))?;
    let step_days = rrule_step_days(rrule, anchor_date)?;

    let mut candidate_date = anchor_date
        .checked_add(span_days(step_days, rrule)?)
        .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;
    let mut candidate_zoned = resolve_local_datetime(candidate_date, anchor_time, &tz)
        .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;

    if candidate_zoned.timestamp() <= after_utc {
        let after_local_date = after_utc.to_zoned(tz.clone()).date();
        if after_local_date > candidate_date {
            let diff_days = candidate_date
                .until(after_local_date)
                .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?
                .get_days();
            let periods = i64::from(diff_days) / step_days;
            if periods > 0 {
                let jump = periods
                    .checked_mul(step_days)
                    .ok_or_else(|| TimeParseError::Unrecognized(rrule.to_owned()))?;
                candidate_date = candidate_date
                    .checked_add(span_days(jump, rrule)?)
                    .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;
                candidate_zoned = resolve_local_datetime(candidate_date, anchor_time, &tz)
                    .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;
            }
        }
        for _ in 0..2 {
            if candidate_zoned.timestamp() > after_utc {
                break;
            }
            candidate_date = candidate_date
                .checked_add(span_days(step_days, rrule)?)
                .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;
            candidate_zoned = resolve_local_datetime(candidate_date, anchor_time, &tz)
                .map_err(|_| TimeParseError::Unrecognized(rrule.to_owned()))?;
        }
    }

    if candidate_zoned.timestamp() <= after_utc {
        return Err(TimeParseError::Unrecognized(rrule.to_owned()));
    }
    Ok((candidate_date, candidate_zoned.timestamp()))
}

fn rrule_step_days(rrule: &str, anchor_date: Date) -> Result<i64, TimeParseError> {
    if rrule == "FREQ=DAILY" {
        return Ok(1);
    }
    if rrule == "FREQ=WEEKLY" {
        return Ok(7);
    }
    if let Some(day_code) = rrule.strip_prefix("FREQ=WEEKLY;BYDAY=") {
        let wanted = match day_code {
            "MO" => Weekday::Monday,
            "TU" => Weekday::Tuesday,
            "WE" => Weekday::Wednesday,
            "TH" => Weekday::Thursday,
            "FR" => Weekday::Friday,
            "SA" => Weekday::Saturday,
            "SU" => Weekday::Sunday,
            _ => return Err(TimeParseError::Unrecognized(rrule.to_owned())),
        };
        if anchor_date.weekday() != wanted {
            return Err(TimeParseError::Unrecognized(rrule.to_owned()));
        }
        return Ok(7);
    }
    Err(TimeParseError::Unrecognized(rrule.to_owned()))
}

fn resolve_local_datetime(
    date: Date,
    time: Time,
    tz: &TimeZone,
) -> Result<jiff::Zoned, jiff::Error> {
    // `DateTime::to_zoned` uses `Disambiguation::Compatible`:
    // - DST spring-forward gap shifts forward by the transition offset (e.g. 02:00 -> 03:00 EDT).
    // - DST fall-back fold picks the earlier offset deterministically (e.g. 01:00 EDT).
    date.to_datetime(time).to_zoned(tz.clone())
}

fn span_days(days: i64, ctx: &str) -> Result<Span, TimeParseError> {
    if !(0..=MAX_RELATIVE_DAYS).contains(&days) {
        return Err(TimeParseError::Unrecognized(ctx.to_owned()));
    }
    Span::new()
        .try_days(days)
        .map_err(|_| TimeParseError::Unrecognized(ctx.to_owned()))
}

fn span_seconds(seconds: i64, ctx: &str) -> Result<Span, TimeParseError> {
    if !(0..=MAX_RELATIVE_SECONDS).contains(&seconds) {
        return Err(TimeParseError::Unrecognized(ctx.to_owned()));
    }
    Span::new()
        .try_seconds(seconds)
        .map_err(|_| TimeParseError::Unrecognized(ctx.to_owned()))
}

fn is_arabic_or_ascii_punct(ch: char) -> bool {
    ch.is_ascii_punctuation() || matches!(ch, '،' | '؛' | '؟' | '۔' | '…' | '—' | '–')
}

fn slice_after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    for (idx, _) in text.match_indices(word) {
        let before_ok = idx == 0
            || text
                .get(..idx)
                .and_then(|s| s.chars().next_back())
                .is_some_and(|c| c.is_whitespace() || is_arabic_or_ascii_punct(c));
        let end = idx + word.len();
        let after_ok = end == text.len()
            || text
                .get(end..)
                .and_then(|s| s.chars().next())
                .is_some_and(|c| c.is_whitespace() || is_arabic_or_ascii_punct(c));
        if before_ok && after_ok {
            return text.get(end..).map(str::trim);
        }
    }
    None
}

fn parse_relative_duration(clause: &str) -> Option<(i64, i64)> {
    let tokens = tokenize_duration_clause(clause);
    if tokens.is_empty() {
        return None;
    }

    let mut total_days: i64 = 0;
    let mut total_secs: i64 = 0;
    let mut last_unit: Option<DurationUnit> = None;
    let mut idx = 0;

    while idx < tokens.len() {
        let tok = tokens[idx].as_str();

        // Explicit positive integer followed by unit (e.g. "3 ايام", "30 دقيقه", "1 يوم")
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            let value = tok.parse::<i64>().ok()?;
            if value <= 0 {
                return None;
            }
            let unit_tok = tokens.get(idx + 1)?.as_str();
            let unit = parse_counted_unit(unit_tok)?;
            match unit {
                DurationUnit::Day => {
                    total_days = total_days.checked_add(value)?;
                }
                DurationUnit::Hour => {
                    total_secs = total_secs.checked_add(value.checked_mul(3_600)?)?;
                }
                DurationUnit::Minute => {
                    total_secs = total_secs.checked_add(value.checked_mul(60)?)?;
                }
                DurationUnit::Second => {
                    total_secs = total_secs.checked_add(value)?;
                }
            }
            last_unit = Some(unit);
            idx += 2;
            continue;
        }

        // Fractions: "نص" / "نصف", "ربع", "ثلث" (before a unit or trailing after previous unit)
        if let Some((num, den)) = parse_fraction_word(tok) {
            if let Some(unit) = tokens
                .get(idx + 1)
                .and_then(|next_tok| parse_singular_unit(next_tok))
            {
                let add_secs = fraction_of_unit_secs(unit, num, den)?;
                total_secs = total_secs.checked_add(add_secs)?;
                last_unit = Some(unit);
                idx += 2;
                continue;
            }
            let implied_unit = last_unit?;
            let add_secs = fraction_of_unit_secs(implied_unit, num, den)?;
            total_secs = total_secs.checked_add(add_secs)?;
            idx += 1;
            continue;
        }

        // Singular / dual standalone words ("ساعه", "ساعتين", "دقيقه", "دقيقتين", "يوم", ...)
        match tok {
            "ساعه" => {
                total_secs = total_secs.checked_add(3_600)?;
                last_unit = Some(DurationUnit::Hour);
            }
            "ساعتين" => {
                total_secs = total_secs.checked_add(7_200)?;
                last_unit = Some(DurationUnit::Hour);
            }
            "دقيقه" => {
                total_secs = total_secs.checked_add(60)?;
                last_unit = Some(DurationUnit::Minute);
            }
            "دقيقتين" => {
                total_secs = total_secs.checked_add(120)?;
                last_unit = Some(DurationUnit::Minute);
            }
            "ثانيه" => {
                total_secs = total_secs.checked_add(1)?;
                last_unit = Some(DurationUnit::Second);
            }
            "ثانيتين" => {
                total_secs = total_secs.checked_add(2)?;
                last_unit = Some(DurationUnit::Second);
            }
            "يوم" => {
                total_days = total_days.checked_add(1)?;
                last_unit = Some(DurationUnit::Day);
            }
            "يومين" => {
                total_days = total_days.checked_add(2)?;
                last_unit = Some(DurationUnit::Day);
            }
            _ => return None,
        }
        idx += 1;
    }

    if total_days == 0 && total_secs == 0 {
        return None;
    }
    Some((total_days, total_secs))
}

fn tokenize_duration_clause(clause: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = clause.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() || (is_arabic_or_ascii_punct(ch) && ch != '-' && ch != '+') {
            i += 1;
            continue;
        }
        if ch == '-' || ch == '+' || ch.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
            continue;
        }

        let start = i;
        while i < chars.len()
            && !chars[i].is_whitespace()
            && !is_arabic_or_ascii_punct(chars[i])
            && !chars[i].is_ascii_digit()
        {
            i += 1;
        }
        let raw: String = chars[start..i].iter().collect();
        let norm = normalize_for_matching(&raw);
        if norm.is_empty() || norm == "و" {
            continue;
        }
        let stripped = strip_leading_waw_conjunction(&norm);
        if !stripped.is_empty() {
            tokens.push(stripped.to_owned());
        }
    }

    tokens
}

fn strip_leading_waw_conjunction(word: &str) -> &str {
    const CONJUNCTIVE_WORDS: &[&str] = &[
        "نص",
        "نصف",
        "ربع",
        "ثلث",
        "ساعه",
        "ساعتين",
        "ساعات",
        "دقيقه",
        "دقيقتين",
        "دقايق",
        "ثانيه",
        "ثانيتين",
        "ثواني",
        "يوم",
        "يومين",
        "ايام",
    ];
    if let Some(rest) = word
        .strip_prefix('و')
        .filter(|r| CONJUNCTIVE_WORDS.contains(r))
    {
        return rest;
    }
    word
}

fn parse_fraction_word(word: &str) -> Option<(i64, i64)> {
    match word {
        "نص" | "نصف" => Some((1, 2)),
        "ربع" => Some((1, 4)),
        "ثلث" => Some((1, 3)),
        _ => None,
    }
}

fn parse_singular_unit(word: &str) -> Option<DurationUnit> {
    match word {
        "ساعه" => Some(DurationUnit::Hour),
        "دقيقه" => Some(DurationUnit::Minute),
        "ثانيه" => Some(DurationUnit::Second),
        "يوم" => Some(DurationUnit::Day),
        _ => None,
    }
}

fn parse_counted_unit(word: &str) -> Option<DurationUnit> {
    match word {
        "ساعه" | "ساعات" => Some(DurationUnit::Hour),
        "دقيقه" | "دقايق" => Some(DurationUnit::Minute),
        "ثانيه" | "ثواني" => Some(DurationUnit::Second),
        "يوم" | "ايام" => Some(DurationUnit::Day),
        _ => None,
    }
}

fn fraction_of_unit_secs(unit: DurationUnit, num: i64, den: i64) -> Option<i64> {
    let unit_secs = match unit {
        DurationUnit::Hour => 3_600_i64,
        DurationUnit::Minute => 60_i64,
        DurationUnit::Day => 86_400_i64,
        DurationUnit::Second => return None,
    };
    unit_secs.checked_mul(num)?.checked_div(den)
}

fn default_hour_for_period(text: &str) -> i8 {
    let norm = normalize_for_matching(text);
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens
        .iter()
        .any(|t| matches!(*t, "العصر" | "عصر" | "المغرب" | "مغرب"))
    {
        16
    } else if tokens
        .iter()
        .any(|t| matches!(*t, "مساء" | "بالمساء" | "مساءا" | "العشاء" | "عشاء"))
    {
        18
    } else if tokens
        .iter()
        .any(|t| matches!(*t, "الصبح" | "صبح" | "صباح" | "صباحا" | "الفجر" | "فجر"))
    {
        8
    } else {
        9
    }
}

fn extract_explicit_or_default_hour(text: &str, default_hour: i8) -> Result<i8, ()> {
    let after = text
        .split_once("الساعة")
        .or_else(|| text.split_once("الساعه"))
        .map(|(_, rest)| rest);
    let Some(after) = after else {
        return Ok(default_hour);
    };

    let trimmed = after.trim_start_matches(|c: char| c.is_whitespace() || c == ':');
    let first_tok = trimmed.split_whitespace().next().ok_or(())?;
    let cleaned_tok = first_tok.trim_matches(is_arabic_or_ascii_punct);
    if cleaned_tok.is_empty() || !cleaned_tok.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let raw_hour = cleaned_tok.parse::<i8>().map_err(|_| ())?;
    if !(0..=23).contains(&raw_hour) {
        return Err(());
    }
    Ok(apply_period_modifier(raw_hour, text))
}

fn apply_period_modifier(hour: i8, text: &str) -> i8 {
    let norm = normalize_for_matching(text);
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    let is_pm = tokens.iter().any(|t| {
        matches!(
            *t,
            "العصر"
                | "عصر"
                | "المغرب"
                | "مغرب"
                | "العشاء"
                | "عشاء"
                | "مساء"
                | "بالمساء"
                | "مساءا"
        )
    });
    let is_night = tokens
        .iter()
        .any(|t| matches!(*t, "بالليل" | "الليل" | "ليل" | "ليلا"));
    let is_noon = tokens.iter().any(|t| matches!(*t, "الظهر" | "ظهر"));
    let is_am = tokens
        .iter()
        .any(|t| matches!(*t, "الصبح" | "صبح" | "صباح" | "صباحا" | "الفجر" | "فجر"));

    if is_pm || (is_noon && (1..=5).contains(&hour)) {
        if (1..=11).contains(&hour) {
            hour + 12
        } else {
            hour
        }
    } else if is_night {
        if hour == 12 {
            0
        } else if (1..=11).contains(&hour) {
            hour + 12
        } else {
            hour
        }
    } else if is_am && hour == 12 {
        0
    } else {
        hour
    }
}

fn next_weekday_on_or_after(date: Date, target: Weekday) -> Date {
    let current = date.weekday().to_monday_zero_offset();
    let wanted = target.to_monday_zero_offset();
    let delta = (7 + wanted - current) % 7;
    Span::new()
        .try_days(i64::from(delta))
        .ok()
        .and_then(|s| date.checked_add(s).ok())
        .unwrap_or(date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_rrule_weekday_mismatch() {
        let anchor_date = Date::constant(2026, 3, 9); // Monday
        let anchor_time = Time::constant(9, 0, 0, 0);
        let after = "2026-03-09T09:00:00Z".parse().expect("valid ts");
        assert!(matches!(
            next_rrule_occurrence(
                "FREQ=WEEKLY;BYDAY=FR",
                anchor_date,
                anchor_time,
                "UTC",
                after
            ),
            Err(TimeParseError::Unrecognized(_))
        ));
        assert!(matches!(
            next_rrule_occurrence("FREQ=INVALID", anchor_date, anchor_time, "UTC", after),
            Err(TimeParseError::Unrecognized(_))
        ));
    }

    #[test]
    fn rejects_spaced_negative_and_trailing_garbage_relative_duration() {
        let now = "2026-03-08T10:00:00Z".parse().expect("valid ts");
        assert!(matches!(
            parse_arabic_time("بعد - 3 أيام", now, "UTC"),
            Err(TimeParseError::Unrecognized(_))
        ));
        assert!(matches!(
            parse_arabic_time("بعد وقت غير معروف", now, "UTC"),
            Err(TimeParseError::Unrecognized(_))
        ));
    }
}
