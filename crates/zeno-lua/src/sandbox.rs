//! What a plugin's state is made with, and the four `os` functions it keeps
//! (`docs/lua-plugins.md`, section 7.1).
//!
//! A state has `base`, `string`, `table`, `math`, `utf8` and `coroutine`. It has no `io`, no
//! `debug` and no `package`. The globals that load code or steer the collector are removed by
//! the prelude, which also replaces `require` and `print`.

use std::sync::Arc;

use mlua::{Lua, LuaOptions, StdLib, Table, Value};

use crate::host::Clock;

pub(crate) fn new_state(memory_bytes: usize) -> mlua::Result<Lua> {
    let libraries =
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE;
    let lua = Lua::new_with(libraries, LuaOptions::new())?;
    lua.set_memory_limit(memory_bytes)?;
    Ok(lua)
}

/// `os.time`, `os.date`, `os.clock` and `os.difftime`, reading the runtime's clock so that a
/// test's fake clock governs them.
pub(crate) fn os_table(lua: &Lua, clock: &Arc<dyn Clock>) -> mlua::Result<Table> {
    let os = lua.create_table()?;

    let reads = Arc::clone(clock);
    os.set(
        "time",
        lua.create_function(move |_, when: Option<Table>| {
            let Some(when) = when else {
                return Ok(i64::try_from(reads.now_ms() / 1000).unwrap_or(i64::MAX));
            };
            let field = |name: &str, default: Option<i64>| match when.get::<Option<i64>>(name)? {
                Some(value) => Ok(value),
                None => default.ok_or_else(|| {
                    mlua::Error::runtime(format!("os.time: field '{name}' missing in date table"))
                }),
            };
            let days =
                days_from_civil(field("year", None)?, field("month", None)?, field("day", None)?);
            let local = days * 86_400
                + field("hour", Some(12))? * 3600
                + field("min", Some(0))? * 60
                + field("sec", Some(0))?;
            let at_ms = u64::try_from(local.saturating_mul(1000)).unwrap_or(0);
            Ok(local - i64::from(reads.utc_offset_s(at_ms)))
        })?,
    )?;

    let reads = Arc::clone(clock);
    os.set("clock", lua.create_function(move |_, ()| Ok(reads.monotonic().as_secs_f64()))?)?;

    os.set(
        "difftime",
        lua.create_function(|_, (later, earlier): (f64, Option<f64>)| {
            Ok(later - earlier.unwrap_or(0.0))
        })?,
    )?;

    let reads = Arc::clone(clock);
    os.set(
        "date",
        lua.create_function(move |lua, (format, time): (Option<String>, Option<i64>)| {
            let format = format.unwrap_or_else(|| "%c".to_string());
            let seconds = time.unwrap_or_else(|| i64::try_from(reads.now_ms() / 1000).unwrap_or(0));
            let (format, offset_s) = if let Some(utc) = format.strip_prefix('!') {
                (utc.to_string(), 0)
            } else {
                let at_ms = u64::try_from(seconds.saturating_mul(1000)).unwrap_or(0);
                (format, reads.utc_offset_s(at_ms))
            };
            let moment = Moment::at(seconds + i64::from(offset_s), offset_s);
            if format.starts_with("*t") {
                return Ok(Value::Table(moment.table(lua)?));
            }
            let text = moment.format(&format).map_err(mlua::Error::runtime)?;
            Ok(Value::String(lua.create_string(text)?))
        })?,
    )?;

    Ok(os)
}

/// Days since 1970-01-01 of a civil date. Months and days past their range carry over, as
/// `os.time` allows.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year + (month - 1).div_euclid(12);
    let month = (month - 1).rem_euclid(12) + 1;
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468 + day - 1
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

const WEEKDAYS: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// One moment broken into the parts a calendar shows.
struct Moment {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    /// Sunday is 0.
    weekday: i64,
    /// January 1st is 1.
    day_of_year: i64,
    offset_s: i32,
}

impl Moment {
    /// From seconds since the epoch already shifted into the zone to show.
    fn at(shifted_seconds: i64, offset_s: i32) -> Moment {
        let days = shifted_seconds.div_euclid(86_400);
        let within = shifted_seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Moment {
            year,
            month,
            day,
            hour: within / 3600,
            minute: within % 3600 / 60,
            second: within % 60,
            weekday: (days + 4).rem_euclid(7),
            day_of_year: days - days_from_civil(year, 1, 1) + 1,
            offset_s,
        }
    }

    fn table(&self, lua: &Lua) -> mlua::Result<Table> {
        let table = lua.create_table()?;
        table.set("year", self.year)?;
        table.set("month", self.month)?;
        table.set("day", self.day)?;
        table.set("hour", self.hour)?;
        table.set("min", self.minute)?;
        table.set("sec", self.second)?;
        table.set("wday", self.weekday + 1)?;
        table.set("yday", self.day_of_year)?;
        table.set("isdst", false)?;
        Ok(table)
    }

    fn format(&self, format: &str) -> Result<String, String> {
        let weekday = WEEKDAYS[usize::try_from(self.weekday).unwrap_or(0)];
        let month = MONTHS[usize::try_from(self.month - 1).unwrap_or(0)];
        let mut text = String::new();
        let mut characters = format.chars();
        while let Some(character) = characters.next() {
            if character != '%' {
                text.push(character);
                continue;
            }
            let Some(conversion) = characters.next() else {
                return Err("os.date: the format ends in a lone `%`".to_string());
            };
            let piece = match conversion {
                'Y' => self.year.to_string(),
                'y' => format!("{:02}", self.year.rem_euclid(100)),
                'm' => format!("{:02}", self.month),
                'd' => format!("{:02}", self.day),
                'H' => format!("{:02}", self.hour),
                'M' => format!("{:02}", self.minute),
                'S' => format!("{:02}", self.second),
                'j' => format!("{:03}", self.day_of_year),
                'p' => if self.hour < 12 { "AM" } else { "PM" }.to_string(),
                'I' => format!("{:02}", (self.hour + 11) % 12 + 1),
                'A' => weekday.to_string(),
                'a' => weekday[..3].to_string(),
                'B' => month.to_string(),
                'b' => month[..3].to_string(),
                'F' => self.format("%Y-%m-%d")?,
                'T' | 'X' => self.format("%H:%M:%S")?,
                'R' => self.format("%H:%M")?,
                'D' | 'x' => self.format("%m/%d/%y")?,
                'c' => self.format("%Y-%m-%d %H:%M:%S")?,
                'z' => {
                    let sign = if self.offset_s < 0 { '-' } else { '+' };
                    let minutes = self.offset_s.unsigned_abs() / 60;
                    format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
                }
                '%' => "%".to_string(),
                other => {
                    return Err(format!(
                        "os.date: `%{other}` is not a conversion a plugin's os.date has"
                    ));
                }
            };
            text.push_str(&piece);
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::FakeClock;

    fn state() -> (Lua, Arc<FakeClock>) {
        let lua = new_state(16 * 1024 * 1024).unwrap();
        let clock = Arc::new(FakeClock::new());
        let reads: Arc<dyn Clock> = clock.clone();
        lua.globals().set("os", os_table(&lua, &reads).unwrap()).unwrap();
        (lua, clock)
    }

    #[test]
    fn a_state_has_no_way_to_the_machine() {
        let (lua, _) = state();
        for missing in ["io", "debug", "package", "os.execute", "os.getenv", "os.remove", "os.exit"]
        {
            let found: Value = lua.load(format!("return {missing}")).eval().unwrap();
            assert!(found.is_nil(), "{missing} is reachable");
        }
    }

    #[test]
    fn dates_follow_the_fake_clock_and_its_offset() {
        let (lua, clock) = state();
        let read = |source: &str| lua.load(source).eval::<String>().unwrap();
        assert_eq!(
            read("return os.date('%Y-%m-%d %H:%M:%S %A %j')"),
            "2026-01-01 00:00:00 Thursday 001"
        );
        clock.advance(std::time::Duration::from_secs(36 * 3600 + 61));
        assert_eq!(read("return os.date('%F %T')"), "2026-01-02 12:01:01");
        clock.set_utc_offset_s(-5 * 3600);
        assert_eq!(read("return os.date('%R %z')"), "07:01 -0500");
        assert_eq!(read("return os.date('!%R %z')"), "12:01 +0000");
        assert_eq!(read("return tostring(os.date('*t').hour)"), "7");
    }

    #[test]
    fn a_date_table_becomes_the_time_it_names() {
        let (lua, clock) = state();
        let time = |source: &str| lua.load(source).eval::<i64>().unwrap();
        let start = i64::try_from(FakeClock::START_MS / 1000).unwrap();
        assert_eq!(time("return os.time()"), start);
        assert_eq!(time("return os.time{ year = 2026, month = 1, day = 1, hour = 0 }"), start);
        assert_eq!(
            time("return os.time{ year = 2025, month = 13, day = 2, hour = 0 }"),
            start + 86_400
        );
        assert_eq!(time("return os.time(os.date('*t'))"), start);
        clock.set_utc_offset_s(3600);
        assert_eq!(time("return os.time{ year = 2026, month = 1, day = 1, hour = 1 }"), start);
        assert!(lua.load("return os.time{ year = 2026 }").eval::<i64>().is_err());
    }

    #[test]
    fn a_conversion_os_date_lacks_is_an_error_that_names_it() {
        let (lua, _) = state();
        let error = lua.load("return os.date('%U')").eval::<String>().unwrap_err().to_string();
        assert!(error.contains("`%U` is not a conversion"), "{error}");
    }
}
