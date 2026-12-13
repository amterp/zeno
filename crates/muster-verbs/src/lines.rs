//! The focus and follow-up prompt a compaction or clear can type. The daemon and plugin tests
//! use the same validation.

const COMPACT_TEXT_BYTES: usize = 64 * 1024;

/// A compaction's focus and the prompt to carry on with, each trimmed and none when blank, or
/// why one cannot be typed.
pub fn compact_lines<'a>(
    focus: Option<&'a str>,
    then: Option<&'a str>,
) -> Result<(Option<&'a str>, Option<&'a str>), String> {
    let focus = checked_text(
        focus,
        false,
        "a focus",
        "a longer brief belongs in a message (`muster msg post`)",
    )?;
    Ok((focus, then_prompt(then)?))
}

/// The prompt to carry on with once a compaction or a clear has run, trimmed and none when
/// blank, or why it cannot be typed.
pub fn then_prompt(then: Option<&str>) -> Result<Option<&str>, String> {
    checked_text(
        then,
        true,
        "a prompt to carry on with",
        "a longer brief belongs in a file the prompt names",
    )
}

fn checked_text<'a>(
    text: Option<&'a str>,
    multiline: bool,
    what: &str,
    longer: &str,
) -> Result<Option<&'a str>, String> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().any(|ch| ch.is_control() && !(multiline && ch == '\n')) {
        let forbidden = if multiline {
            "control characters other than a line feed"
        } else {
            "a newline or any other control character"
        };
        return Err(format!("{what} cannot hold {forbidden}"));
    }
    if text.len() > COMPACT_TEXT_BYTES {
        return Err(format!(
            "{what} is at most {COMPACT_TEXT_BYTES} bytes, and this one is {}; {longer}",
            text.len()
        ));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_trimmed_and_a_blank_one_is_none() {
        assert_eq!(then_prompt(Some("  carry on\nwith this  ")), Ok(Some("carry on\nwith this")));
        assert_eq!(then_prompt(Some(" \t ")), Ok(None));
        assert_eq!(compact_lines(None, None), Ok((None, None)));
    }

    #[test]
    fn a_line_over_the_cap_or_holding_a_control_character_is_refused() {
        let fits = "x".repeat(COMPACT_TEXT_BYTES);
        let long = "x".repeat(COMPACT_TEXT_BYTES + 1);
        assert_eq!(compact_lines(Some(&fits), None), Ok((Some(fits.as_str()), None)));
        assert!(compact_lines(Some(&long), None).unwrap_err().contains("at most 65536 bytes"));
        assert!(compact_lines(None, Some(&long)).unwrap_err().starts_with("a prompt to carry"));
        for control in ["keep\nthis", "ring\u{7}", "a\rb"] {
            assert!(
                compact_lines(Some(control), None).unwrap_err().contains("control character"),
                "{control:?}"
            );
        }
    }
}
