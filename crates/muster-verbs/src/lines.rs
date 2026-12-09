//! The lines a compaction or a clear types at an agent's prompt after its command: the focus for
//! the summary and the prompt to carry on with. A daemon refuses a try whose line it cannot type,
//! and a plugin's tests refuse it by these same rules.

/// The longest line typed after an agent's compact or clear command: a line, not a brief.
pub const TYPED_LINE_BYTES: usize = 512;

/// A compaction's focus and the prompt to carry on with, each trimmed and none when blank, or
/// why one cannot be typed.
pub fn compact_lines<'a>(
    focus: Option<&'a str>,
    then: Option<&'a str>,
) -> Result<(Option<&'a str>, Option<&'a str>), String> {
    let focus =
        typed_line(focus, "a focus", "a longer brief belongs in a message (`muster msg post`)")?;
    Ok((focus, then_line(then)?))
}

/// The prompt to carry on with once a compaction or a clear has run, trimmed and none when
/// blank, or why it cannot be typed.
pub fn then_line(then: Option<&str>) -> Result<Option<&str>, String> {
    typed_line(
        then,
        "a prompt to carry on with",
        "a longer brief belongs in a file the prompt names",
    )
}

/// `text` trimmed, or none when it is blank, when it can be typed at an agent's prompt as one
/// line; refused otherwise, `what` naming it and `longer` saying where a longer one belongs.
fn typed_line<'a>(
    text: Option<&'a str>,
    what: &str,
    longer: &str,
) -> Result<Option<&'a str>, String> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().any(char::is_control) {
        return Err(format!(
            "{what} is typed at the agent's prompt as one line, so it cannot hold a newline or \
             any other control character"
        ));
    }
    if text.len() > TYPED_LINE_BYTES {
        return Err(format!(
            "{what} is at most {TYPED_LINE_BYTES} bytes, and this one is {}; {longer}",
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
        assert_eq!(then_line(Some("  carry on  ")), Ok(Some("carry on")));
        assert_eq!(then_line(Some(" \t ")), Ok(None));
        assert_eq!(compact_lines(None, None), Ok((None, None)));
    }

    #[test]
    fn a_line_over_the_cap_or_holding_a_control_character_is_refused() {
        let fits = "x".repeat(TYPED_LINE_BYTES);
        let long = "x".repeat(TYPED_LINE_BYTES + 1);
        assert_eq!(compact_lines(Some(&fits), None), Ok((Some(fits.as_str()), None)));
        assert!(compact_lines(Some(&long), None).unwrap_err().contains("at most 512 bytes"));
        assert!(compact_lines(None, Some(&long)).unwrap_err().starts_with("a prompt to carry"));
        for control in ["keep\nthis", "ring\u{7}", "a\rb"] {
            assert!(
                compact_lines(Some(control), None).unwrap_err().contains("one line"),
                "{control:?}"
            );
        }
    }
}
