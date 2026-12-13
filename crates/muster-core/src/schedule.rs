//! When a schedule is due: clock times, cron expressions, and what to do with a due time that
//! was reached late (`docs/cli/schedule.md`).
//!
//! Nothing here reads a clock or a time zone. Every function takes the instant it is asked
//! about, and where local time matters a [`UtcOffset`], so that a clock change is a test case
//! rather than a day of the year.

use crate::diagnostics::clock::civil_from_days;

/// How far local time is ahead of UTC at an instant: milliseconds since the Unix epoch in,
/// seconds out.
pub type UtcOffset<'a> = &'a dyn Fn(u64) -> i32;

const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// How late a due time may be reached and still count as on time. A scheduler always reaches a
/// due time a little after it, so without this a schedule with no catch-up would never run.
pub const ON_TIME_MS: u64 = 30 * 1000;

/// What to do about a due time, given when it is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Not yet.
    Wait,
    /// Run it. `caught_up` when it was reached too late to be on time and runs only because its
    /// catch-up allows.
    Fire { caught_up: bool },
    /// Reached too late, and not to be run.
    Missed,
}

pub fn due(due_at_ms: u64, now_ms: u64, catch_up_ms: u64) -> Due {
    if now_ms < due_at_ms {
        return Due::Wait;
    }
    let late_ms = now_ms - due_at_ms;
    if late_ms <= ON_TIME_MS {
        Due::Fire { caught_up: false }
    } else if late_ms <= catch_up_ms {
        Due::Fire { caught_up: true }
    } else {
        Due::Missed
    }
}

/// The longest id a schedule may have.
pub const ID_MAX_BYTES: usize = 64;

pub const MAX_ARGV_BYTES: usize = 64 * 1024;

pub fn check_command(argv: &[String]) -> Result<(), String> {
    if argv.first().is_none_or(String::is_empty) {
        return Err("a schedule needs a command to run".into());
    }
    let argv_bytes: usize = argv.iter().map(String::len).sum();
    if argv_bytes > MAX_ARGV_BYTES || argv.iter().any(|word| word.contains('\0')) {
        return Err(format!(
            "that command cannot be kept: it is {argv_bytes} bytes, more than \
             {MAX_ARGV_BYTES}, or holds a NUL; put it in a script and schedule the script"
        ));
    }
    Ok(())
}

/// Whether `id` can name a schedule: lowercase letters, digits, `.`, `_` and `-`, starting with
/// a letter or digit. It becomes part of a file name, and is typed on a command line.
pub fn check_id(id: &str) -> Result<(), String> {
    let first = id.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let rest = id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if first && rest && id.len() <= ID_MAX_BYTES {
        Ok(())
    } else {
        Err(format!(
            "`{id}` cannot be a schedule's id: use lowercase letters, digits, `.`, `_` and `-`, \
             starting with a letter or digit, at most {ID_MAX_BYTES} characters"
        ))
    }
}

fn offset_ms(offset: UtcOffset<'_>, instant_ms: i64) -> i64 {
    i64::from(offset(instant_ms.max(0).cast_unsigned())) * 1000
}

/// The instants at which the local clock reads `local_ms`, earliest first: none for a time a
/// clock change skips, two for one it repeats. `local_ms` counts milliseconds as the epoch
/// would if local time were UTC.
fn instants_reading(local_ms: i64, offset: UtcOffset<'_>) -> Vec<i64> {
    // The offsets on both sides of a clock change. The round trip excludes a skipped time and
    // keeps both copies of a repeated one.
    let mut instants: Vec<i64> = (-2..=2)
        .filter_map(|step| {
            let instant_ms = local_ms - offset_ms(offset, local_ms + step * DAY_MS / 2);
            (instant_ms + offset_ms(offset, instant_ms) == local_ms).then_some(instant_ms)
        })
        .collect();
    instants.sort_unstable();
    instants.dedup();
    instants
}

/// The next instant after `now_ms` at which the local clock reads `given`, an `H:MM` or
/// `HH:MM`.
pub fn next_clock_time(given: &str, now_ms: u64, offset: UtcOffset<'_>) -> Option<u64> {
    let (hours, minutes) = clock_time(given)?;
    let now_ms = i64::try_from(now_ms).ok()?;
    let midnight_ms = (now_ms + offset_ms(offset, now_ms)).div_euclid(DAY_MS) * DAY_MS;
    let today_ms = midnight_ms + hours * HOUR_MS + minutes * MINUTE_MS;
    (0..=2)
        .flat_map(|day| instants_reading(today_ms + day * DAY_MS, offset))
        .filter(|instant_ms| *instant_ms > now_ms)
        .min()
        .map(i64::cast_unsigned)
}

fn clock_time(given: &str) -> Option<(i64, i64)> {
    let (hours, minutes) = given.split_once(':')?;
    let two_digits = |part: &str| {
        !part.is_empty() && part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit())
    };
    if !two_digits(hours) || !two_digits(minutes) || minutes.len() != 2 {
        return None;
    }
    let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours <= 23 && minutes <= 59).then_some((hours, minutes))
}

/// Hinnant's civil-to-days, the inverse of `civil_from_days`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    days_from_civil(year + i64::from(month == 12), month % 12 + 1, 1)
        - days_from_civil(year, month, 1)
}

/// Reads the time a one-shot schedule is for: `HH:MM`, the next time the local clock reads it,
/// or a date and time, `2026-12-10T08:25`, with optional seconds and an optional zone (`Z`,
/// `+01:00`). Without a zone it is local time.
pub fn parse_at(text: &str, now_ms: u64, offset: UtcOffset<'_>) -> Result<u64, String> {
    let wrong = || {
        format!(
            "`{text}` is not a time: write a clock time such as 08:25, or a date and time such \
             as 2026-12-10T08:25 or 2026-12-10T08:25:00+01:00"
        )
    };
    if !text.contains(['T', 't', ' ']) {
        return next_clock_time(text, now_ms, offset).ok_or_else(wrong);
    }
    let (date, time) = text.split_once(['T', 't', ' ']).ok_or_else(wrong)?;
    let (year, month, day) = date_parts(date).ok_or_else(wrong)?;
    let (time, zone_s) = split_zone(time).ok_or_else(wrong)?;
    let (hours, minutes, seconds) = time_parts(time).ok_or_else(wrong)?;
    let local_ms = days_from_civil(year, month, day) * DAY_MS
        + hours * HOUR_MS
        + minutes * MINUTE_MS
        + seconds * 1000;
    let instant_ms = if let Some(zone_s) = zone_s {
        local_ms - zone_s * 1000
    } else {
        let instants = instants_reading(local_ms, offset);
        // A time the clock reads twice is its first reading, unless that one has passed.
        let still_to_come = |instant_ms: &&i64| {
            u64::try_from(**instant_ms).is_ok_and(|instant_ms| instant_ms > now_ms)
        };
        *instants.iter().find(still_to_come).or(instants.first()).ok_or_else(|| {
            format!("`{text}` is a time the local clock skips, at a change of its offset")
        })?
    };
    match u64::try_from(instant_ms) {
        Ok(instant_ms) if instant_ms > now_ms => Ok(instant_ms),
        _ => Err(format!("`{text}` is in the past")),
    }
}

fn digits(part: &str, length: usize) -> Option<i64> {
    (part.len() == length && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
}

fn date_parts(date: &str) -> Option<(i64, i64, i64)> {
    let mut parts = date.split('-');
    let (year, month, day) =
        (digits(parts.next()?, 4)?, digits(parts.next()?, 2)?, digits(parts.next()?, 2)?);
    let real = parts.next().is_none()
        && (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day);
    real.then_some((year, month, day))
}

fn time_parts(time: &str) -> Option<(i64, i64, i64)> {
    let mut parts = time.split(':');
    let (hours, minutes) = (digits(parts.next()?, 2)?, digits(parts.next()?, 2)?);
    let seconds = match parts.next() {
        Some(seconds) => digits(seconds, 2)?,
        None => 0,
    };
    (parts.next().is_none() && hours <= 23 && minutes <= 59 && seconds <= 59)
        .then_some((hours, minutes, seconds))
}

/// Splits a zone off the end of a time: `Z`, `+01:00` or `-0500`. The zone is in seconds.
fn split_zone(time: &str) -> Option<(&str, Option<i64>)> {
    if let Some(time) = time.strip_suffix(['Z', 'z']) {
        return Some((time, Some(0)));
    }
    let Some(at) = time.rfind(['+', '-']) else { return Some((time, None)) };
    let (time, zone) = time.split_at(at);
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let zone = &zone[1..];
    let (hours, minutes) = match zone.split_once(':') {
        Some((hours, minutes)) => (digits(hours, 2)?, digits(minutes, 2)?),
        None => (digits(zone.get(..2)?, 2)?, digits(zone.get(2..)?, 2)?),
    };
    (hours <= 23 && minutes <= 59).then_some((time, Some(sign * (hours * 3600 + minutes * 60))))
}

/// An instant as local time with its offset, `2026-12-10 08:25:00 +01:00`.
pub fn format_local(at_ms: u64, offset_s: i32) -> String {
    let local_ms = i64::try_from(at_ms).unwrap_or(i64::MAX / 2) + i64::from(offset_s) * 1000;
    let (year, month, day) = civil_from_days(local_ms.div_euclid(DAY_MS));
    let of_day = local_ms.rem_euclid(DAY_MS) / 1000;
    let sign = if offset_s < 0 { '-' } else { '+' };
    let zone = offset_s.unsigned_abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} {sign}{:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        zone / 60,
        zone % 60
    )
}

/// An instant as the local clock reads it, `08:25`.
pub fn format_clock(at_ms: u64, offset_s: i32) -> String {
    let local_ms = i64::try_from(at_ms).unwrap_or(i64::MAX / 2) + i64::from(offset_s) * 1000;
    let of_day = local_ms.rem_euclid(DAY_MS) / MINUTE_MS;
    format!("{:02}:{:02}", of_day / 60, of_day % 60)
}

/// A five-field cron expression: minute, hour, day of month, month, day of week.
///
/// Each field is `*`, a number, a range `a-b`, a list of those separated by commas, and any of
/// them with a step, `*/15` or `8-18/2`. Months and weekdays may be three-letter names, and
/// both 0 and 7 are Sunday. When the day of month and the day of week are both given, a day
/// matching either one is taken, as cron has always done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
}

const MONTHS: [&str; 12] =
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// How far ahead a cron's next occurrence is looked for. 29 February on a given weekday can be
/// 28 years away, and an expression such as `0 0 31 2 *` never occurs at all.
const CRON_HORIZON_DAYS: i64 = 366 * 29;

impl Cron {
    pub fn parse(text: &str) -> Result<Cron, String> {
        let fields: Vec<&str> = text.split_ascii_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields[..] else {
            return Err(format!(
                "`{text}` is not a cron expression: it takes five fields, minute, hour, day of \
                 month, month and day of week, as in \"*/15 9-17 * * mon-fri\""
            ));
        };
        let field = |given: &str, what: &str, low: u32, high: u32, names: &[&str]| {
            cron_field(given, low, high, names)
                .map_err(|why| format!("`{text}` is not a cron expression: its {what}, {why}"))
        };
        let weekdays_set = field(weekdays, "day of week", 0, 7, &WEEKDAYS)?;
        let cron = Cron {
            minutes: field(minutes, "minute", 0, 59, &[])?,
            hours: field(hours, "hour", 0, 23, &[])?,
            days: field(days, "day of month", 1, 31, &[])?,
            months: field(months, "month", 1, 12, &MONTHS)?,
            // 7 is Sunday too.
            weekdays: (weekdays_set | (weekdays_set >> 7)) & 0x7f,
            any_day: days == "*",
            any_weekday: weekdays == "*",
        };
        Ok(cron)
    }

    fn takes_day(&self, days: i64) -> bool {
        let (_, month, day) = civil_from_days(days);
        // 1 January 1970 was a Thursday.
        let weekday = (days + 4).rem_euclid(7);
        let on_day = self.days & (1 << day) != 0;
        let on_weekday = self.weekdays & (1 << weekday) != 0;
        let day_matches = match (self.any_day, self.any_weekday) {
            (false, false) => on_day || on_weekday,
            _ => on_day && on_weekday,
        };
        self.months & (1 << month) != 0 && day_matches
    }

    /// The first instant after `after_ms` at which the local clock reads a time this expression
    /// takes. A time a clock change skips does not occur, and one it repeats occurs once, at
    /// its first copy. None when nothing occurs in the next 29 years.
    pub fn next_after(&self, after_ms: u64, offset: UtcOffset<'_>) -> Option<u64> {
        let after_ms = i64::try_from(after_ms).ok()?;
        // A day early, so that an offset change cannot hide an occurrence still to come.
        let first_day = (after_ms + offset_ms(offset, after_ms)).div_euclid(DAY_MS) - 1;
        (first_day..first_day + CRON_HORIZON_DAYS)
            .filter(|day| self.takes_day(*day))
            .find_map(|day| {
                let times = (0..24)
                    .filter(|hour| self.hours & (1 << hour) != 0)
                    .flat_map(|hour| (0..60).map(move |minute| (hour, minute)))
                    .filter(|(_, minute)| self.minutes & (1 << minute) != 0);
                times
                    .filter_map(|(hour, minute)| {
                        let local_ms = day * DAY_MS + hour * HOUR_MS + minute * MINUTE_MS;
                        instants_reading(local_ms, offset).first().copied()
                    })
                    .find(|instant_ms| *instant_ms > after_ms)
            })
            .map(i64::cast_unsigned)
    }
}

/// The values a cron field takes, as a bit for each.
fn cron_field(given: &str, low: u32, high: u32, names: &[&str]) -> Result<u64, String> {
    let value = |part: &str| -> Result<u32, String> {
        let by_name = names.iter().position(|name| part.eq_ignore_ascii_case(name));
        let number = match by_name {
            Some(at) => u32::try_from(at).unwrap_or(0) + low,
            None => part
                .parse()
                .ok()
                .filter(|_| part.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| format!("`{given}`, has `{part}`, which is not a value"))?,
        };
        if (low..=high).contains(&number) {
            Ok(number)
        } else {
            Err(format!("`{given}`, has {number}, outside {low} to {high}"))
        }
    };
    let mut taken = 0u64;
    for item in given.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => {
                let step: usize = step
                    .parse()
                    .ok()
                    .filter(|count| *count > 0 && step.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or_else(|| format!("`{given}`, has the step `{step}`"))?;
                (range, Some(step))
            }
            None => (item, None),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((from, to)) => (value(from)?, value(to)?),
            // `5/15` runs from 5 to the end of the field, as in cron.
            None if step.is_some() => (value(range)?, high),
            None => {
                let one = value(range)?;
                (one, one)
            }
        };
        if from > to {
            return Err(format!("`{given}`, has the range `{range}`, which runs backwards"));
        }
        for number in (from..=to).step_by(step.unwrap_or(1)) {
            taken |= 1 << number;
        }
    }
    Ok(taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTC: UtcOffset<'static> = &|_| 0;

    /// Midnight UTC on a date.
    fn day_ms(year: i64, month: i64, day: i64) -> u64 {
        (days_from_civil(year, month, day) * DAY_MS).cast_unsigned()
    }

    fn at(year: i64, month: i64, day: i64, hour: u64, minute: u64) -> u64 {
        day_ms(year, month, day) + hour * 3_600_000 + minute * 60_000
    }

    fn next(cron: &str, after_ms: u64) -> Option<u64> {
        Cron::parse(cron).unwrap().next_after(after_ms, UTC)
    }

    #[test]
    fn a_due_time_runs_on_time_within_the_tolerance_and_late_only_within_its_catch_up() {
        assert_eq!(due(1000, 999, 0), Due::Wait);
        assert_eq!(due(1000, 1000, 0), Due::Fire { caught_up: false });
        assert_eq!(due(1000, 1000 + ON_TIME_MS, 0), Due::Fire { caught_up: false });
        assert_eq!(due(1000, 1001 + ON_TIME_MS, 0), Due::Missed);
        assert_eq!(due(1000, 1001 + ON_TIME_MS, 3_600_000), Due::Fire { caught_up: true });
        assert_eq!(due(1000, 1000 + 3_600_000, 3_600_000), Due::Fire { caught_up: true });
        assert_eq!(due(1000, 1001 + 3_600_000, 3_600_000), Due::Missed);
        // A catch-up shorter than the tolerance changes nothing.
        assert_eq!(due(1000, 1000 + ON_TIME_MS, 1), Due::Fire { caught_up: false });
    }

    #[test]
    fn an_id_is_lowercase_and_safe_in_a_file_name() {
        for id in ["s_k3f9a2", "nightly", "a", "0", "build.report-2"] {
            assert!(check_id(id).is_ok(), "{id}");
        }
        let long = "a".repeat(ID_MAX_BYTES + 1);
        for id in ["", "Nightly", "-x", ".x", "a b", "a/b", "é", long.as_str()] {
            assert!(check_id(id).is_err(), "{id}");
        }
        assert!(check_id(&"a".repeat(ID_MAX_BYTES)).is_ok());
    }

    #[test]
    fn a_clock_time_is_the_next_time_the_local_clock_reads_it() {
        let start = day_ms(2026, 12, 9);
        assert_eq!(next_clock_time("00:30", start, UTC), Some(start + 30 * 60 * 1000));
        assert_eq!(next_clock_time("0:00", start, UTC), Some(start + 24 * 60 * 60 * 1000));
        let behind: UtcOffset<'_> = &|_| -5 * 3600;
        assert_eq!(next_clock_time("20:00", start, behind), Some(start + 60 * 60 * 1000));
        for wrong in ["24:00", "12:60", "noon", "12", "1:2", "12:345", ":30", "12:"] {
            assert_eq!(next_clock_time(wrong, start, UTC), None, "{wrong}");
        }
    }

    /// A zone an hour ahead of UTC from `change_at_ms`, or until it.
    fn zone(change_at_ms: u64, before_s: i32, after_s: i32) -> impl Fn(u64) -> i32 {
        move |at_ms| if at_ms < change_at_ms { before_s } else { after_s }
    }

    #[test]
    fn a_clock_time_skips_a_gap_and_can_select_the_second_copy_of_a_repeated_minute() {
        let midnight_ms = day_ms(2026, 3, 8);
        let minute_ms = 60_000;
        let change_at_ms = midnight_ms + 120 * minute_ms;
        let spring = zone(change_at_ms, 0, 3600);
        let tomorrow_ms = midnight_ms + DAY_MS.cast_unsigned();
        assert_eq!(
            next_clock_time("02:30", midnight_ms, &spring),
            Some(tomorrow_ms + 90 * minute_ms)
        );
        let fall = zone(change_at_ms, 3600, 0);
        assert_eq!(
            next_clock_time("02:30", midnight_ms + 105 * minute_ms, &fall),
            Some(midnight_ms + 150 * minute_ms)
        );
    }

    #[test]
    fn a_date_and_time_is_local_unless_it_names_its_zone() {
        let now = at(2026, 12, 9, 12, 0);
        let ahead: UtcOffset<'_> = &|_| 3600;
        assert_eq!(parse_at("2026-12-10T08:25", now, UTC), Ok(at(2026, 12, 10, 8, 25)));
        assert_eq!(parse_at("2026-12-10 08:25", now, UTC), Ok(at(2026, 12, 10, 8, 25)));
        assert_eq!(parse_at("2026-12-10T08:25", now, ahead), Ok(at(2026, 12, 10, 7, 25)));
        assert_eq!(parse_at("2026-12-10T08:25:30", now, UTC), Ok(at(2026, 12, 10, 8, 25) + 30_000));
        assert_eq!(parse_at("2026-12-10T08:25Z", now, ahead), Ok(at(2026, 12, 10, 8, 25)));
        assert_eq!(parse_at("2026-12-10T08:25:00+01:00", now, UTC), Ok(at(2026, 12, 10, 7, 25)));
        assert_eq!(parse_at("2026-12-10T08:25-0500", now, UTC), Ok(at(2026, 12, 10, 13, 25)));
        assert_eq!(parse_at("13:00", now, UTC), Ok(at(2026, 12, 9, 13, 0)));
        assert_eq!(parse_at("11:00", now, UTC), Ok(at(2026, 12, 10, 11, 0)));
    }

    #[test]
    fn a_time_that_is_past_skipped_or_malformed_is_refused_saying_which() {
        let now = at(2026, 12, 9, 12, 0);
        assert!(parse_at("2026-12-09T11:59", now, UTC).unwrap_err().contains("in the past"));
        assert!(parse_at("2026-12-09T12:00", now, UTC).unwrap_err().contains("in the past"));
        let change_at_ms = at(2027, 3, 14, 2, 0);
        let spring = zone(change_at_ms, 0, 3600);
        assert!(parse_at("2027-03-14T02:30", now, &spring).unwrap_err().contains("skips"));
        for wrong in [
            "tomorrow",
            "2026-12-10",
            "2026-13-01T00:00",
            "2026-02-30T00:00",
            "2026-12-10T24:00",
            "2026-12-10T08",
            "2026-12-10T08:25:61",
            "2026-12-10T08:25+1",
            "26-12-10T08:25",
            "2026-12-10T8:25",
        ] {
            assert!(parse_at(wrong, now, UTC).unwrap_err().contains("is not a time"), "{wrong}");
        }
        assert_eq!(parse_at("2028-02-29T00:00", now, UTC), Ok(day_ms(2028, 2, 29)));
    }

    #[test]
    fn an_instant_prints_as_local_time_with_its_offset() {
        let instant = at(2026, 12, 10, 7, 25);
        assert_eq!(format_local(instant, 3600), "2026-12-10 08:25:00 +01:00");
        assert_eq!(format_local(instant, -(5 * 3600 + 1800)), "2026-12-10 01:55:00 -05:30");
        assert_eq!(format_local(instant, 0), "2026-12-10 07:25:00 +00:00");
        assert_eq!(format_clock(instant, 3600), "08:25");
        assert_eq!(format_clock(at(2026, 12, 10, 23, 30), 3600), "00:30");
    }

    #[test]
    fn a_cron_takes_the_next_minute_its_fields_allow() {
        // 9 December 2026 is a Wednesday.
        let now = at(2026, 12, 9, 12, 0);
        assert_eq!(next("* * * * *", now), Some(now + 60_000));
        assert_eq!(next("* * * * *", now + 1), Some(now + 60_000));
        assert_eq!(next("*/15 * * * *", now + 60_000), Some(at(2026, 12, 9, 12, 15)));
        assert_eq!(next("30 8 * * *", now), Some(at(2026, 12, 10, 8, 30)));
        assert_eq!(next("0 9-17/4 * * *", now), Some(at(2026, 12, 9, 13, 0)));
        assert_eq!(next("0 9-17/4 * * *", at(2026, 12, 9, 17, 0)), Some(at(2026, 12, 10, 9, 0)));
        assert_eq!(next("5,35 12 * * *", now), Some(at(2026, 12, 9, 12, 5)));
        assert_eq!(next("50/5 12 * * *", now), Some(at(2026, 12, 9, 12, 50)));
        assert_eq!(next("0 0 1 * *", now), Some(day_ms(2027, 1, 1)));
        assert_eq!(next("0 0 * jan *", now), Some(day_ms(2027, 1, 1)));
        assert_eq!(next("0 0 * 3-4 *", now), Some(day_ms(2027, 3, 1)));
    }

    #[test]
    fn a_cron_reads_weekdays_by_number_or_name_with_sunday_as_0_or_7() {
        let now = at(2026, 12, 9, 12, 0);
        let saturday = day_ms(2026, 12, 12);
        let sunday = day_ms(2026, 12, 13);
        let monday = day_ms(2026, 12, 14);
        assert_eq!(next("0 0 * * 0", now), Some(sunday));
        assert_eq!(next("0 0 * * 7", now), Some(sunday));
        assert_eq!(next("0 0 * * SUN", now), Some(sunday));
        assert_eq!(next("0 0 * * mon-fri", now), Some(day_ms(2026, 12, 10)));
        assert_eq!(next("0 0 * * mon-fri", day_ms(2026, 12, 11)), Some(monday));
        assert_eq!(next("0 0 * * sat,sun", now), Some(saturday));
        assert_eq!(next("0 0 * * 6-7", saturday), Some(sunday));
    }

    #[test]
    fn a_cron_with_both_day_fields_takes_a_day_matching_either() {
        let now = at(2026, 12, 9, 12, 0);
        // The 15th is a Tuesday; the Friday before it is the 11th.
        assert_eq!(next("0 0 15 * fri", now), Some(day_ms(2026, 12, 11)));
        assert_eq!(next("0 0 15 * fri", day_ms(2026, 12, 11)), Some(day_ms(2026, 12, 15)));
        // A star in either field leaves the other to decide alone.
        assert_eq!(next("0 0 15 * *", now), Some(day_ms(2026, 12, 15)));
        // A step is a restriction like any other: the 18th is a Friday and an even day.
        assert_eq!(next("0 0 */2 * fri", day_ms(2026, 12, 17)), Some(day_ms(2026, 12, 18)));
        assert_eq!(next("0 0 */2 * fri", day_ms(2026, 12, 18)), Some(day_ms(2026, 12, 19)));
    }

    #[test]
    fn a_cron_finds_a_leap_day_and_gives_up_on_a_date_that_never_comes() {
        let now = at(2026, 12, 9, 12, 0);
        assert_eq!(next("0 0 29 2 *", now), Some(day_ms(2028, 2, 29)));
        assert_eq!(next("0 0 31 2 *", now), None);
        assert_eq!(next("0 0 30 feb *", now), None);
    }

    #[test]
    fn a_cron_skips_a_time_the_clock_skips_and_takes_a_repeated_one_once() {
        let midnight_ms = day_ms(2027, 3, 14);
        let minute_ms = 60_000;
        let change_at_ms = midnight_ms + 120 * minute_ms;
        let spring = zone(change_at_ms, 0, 3600);
        let daily = Cron::parse("30 2 * * *").unwrap();
        // 02:30 does not exist on the day of the change, so the next one is the day after.
        assert_eq!(
            daily.next_after(midnight_ms, &spring),
            Some(midnight_ms + DAY_MS.cast_unsigned() + 90 * minute_ms)
        );
        // Every half hour across it: 01:30, then 03:00, which is the instant 02:00 would have
        // been.
        let half_hourly = Cron::parse("*/30 * * * *").unwrap();
        let before = midnight_ms + 90 * minute_ms;
        assert_eq!(half_hourly.next_after(before, &spring), Some(change_at_ms));
        assert_eq!(
            half_hourly.next_after(change_at_ms, &spring),
            Some(change_at_ms + 30 * minute_ms)
        );

        // The clock reads 01:00 to 02:00 twice: an hour ahead until 01:00 UTC, then level.
        let change_at_ms = midnight_ms + 60 * minute_ms;
        let fall = zone(change_at_ms, 3600, 0);
        let at_0130 = Cron::parse("30 1 * * *").unwrap();
        let first_copy = midnight_ms + 30 * minute_ms;
        assert_eq!(at_0130.next_after(midnight_ms, &fall), Some(first_copy));
        // Its second copy, an hour later, is passed over for the next day's.
        assert_eq!(
            at_0130.next_after(first_copy, &fall),
            Some(midnight_ms + DAY_MS.cast_unsigned() + 90 * minute_ms)
        );
    }

    #[test]
    fn a_cron_follows_the_local_clock_not_utc() {
        let ahead: UtcOffset<'_> = &|_| 2 * 3600;
        let cron = Cron::parse("0 8 * * *").unwrap();
        assert_eq!(cron.next_after(at(2026, 12, 9, 5, 0), ahead), Some(at(2026, 12, 9, 6, 0)));
        assert_eq!(cron.next_after(at(2026, 12, 9, 6, 0), ahead), Some(at(2026, 12, 10, 6, 0)));
        // Local Monday begins while UTC still reads Sunday.
        let mondays = Cron::parse("0 1 * * mon").unwrap();
        assert_eq!(mondays.next_after(at(2026, 12, 9, 0, 0), ahead), Some(at(2026, 12, 13, 23, 0)));
    }

    #[test]
    fn a_malformed_cron_is_refused_naming_the_field() {
        let refusal = |cron: &str| Cron::parse(cron).unwrap_err();
        assert!(refusal("* * * *").contains("five fields"));
        assert!(refusal("* * * * * *").contains("five fields"));
        assert!(refusal("").contains("five fields"));
        assert!(refusal("60 * * * *").contains("its minute"));
        assert!(refusal("* 24 * * *").contains("its hour"));
        assert!(refusal("* * 0 * *").contains("its day of month"));
        assert!(refusal("* * * 13 *").contains("its month"));
        assert!(refusal("* * * * 8").contains("its day of week"));
        assert!(refusal("* * * * funday").contains("not a value"));
        assert!(refusal("*/0 * * * *").contains("step"));
        assert!(refusal("*/x * * * *").contains("step"));
        assert!(refusal("5-1 * * * *").contains("backwards"));
        assert!(refusal("1,,2 * * * *").contains("not a value"));
        assert!(refusal("+5 * * * *").contains("not a value"));
        assert!(refusal("@daily").contains("five fields"));
    }
}
