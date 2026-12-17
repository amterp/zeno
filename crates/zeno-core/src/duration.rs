//! Durations as a plugin writes them: a whole number and a unit, `"500ms"`, `"10s"`, `"2m"`,
//! `"1h"`, `"1d"` (`docs/lua-plugins.md`, section 8.3).

use std::time::Duration;

/// Reads a duration. A bare number is refused: nobody can tell from `zeno.after(30, fn)`
/// whether it means seconds.
pub fn parse(text: &str) -> Result<Duration, String> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = text.split_at(digits);
    let wrong = || {
        format!(
            "`{text}` is not a duration: write a whole number and a unit, as in \"500ms\", \
             \"10s\", \"2m\", \"1h\" or \"1d\""
        )
    };
    let count: u64 = number.parse().map_err(|_| wrong())?;
    let milliseconds = match unit {
        "ms" => Some(count),
        "s" => count.checked_mul(1000),
        "m" => count.checked_mul(60 * 1000),
        "h" => count.checked_mul(60 * 60 * 1000),
        "d" => count.checked_mul(24 * 60 * 60 * 1000),
        _ => return Err(wrong()),
    };
    milliseconds.map(Duration::from_millis).ok_or_else(wrong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_unit_reads_as_its_length() {
        assert_eq!(parse("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse("10s"), Ok(Duration::from_secs(10)));
        assert_eq!(parse("2m"), Ok(Duration::from_mins(2)));
        assert_eq!(parse("1h"), Ok(Duration::from_hours(1)));
        assert_eq!(parse("1d"), parse("24h"));
        assert_eq!(parse("2d"), Ok(Duration::from_hours(48)));
        assert_eq!(parse("0s"), Ok(Duration::ZERO));
    }

    #[test]
    fn a_number_without_a_unit_and_anything_else_is_refused() {
        for wrong in [
            "30",
            "",
            "s",
            "1.5s",
            "-1s",
            "10 s",
            "ten seconds",
            "99999999999999999999h",
            "999999999999999d",
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?} was read as a duration");
        }
    }
}
