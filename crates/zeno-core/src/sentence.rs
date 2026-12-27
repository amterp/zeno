//! Putting text somebody else wrote beside a sentence of Zeno's own.

/// `text` as whole sentences: with a full stop, unless it ends in a mark that already closes one.
/// An error from the OS or from Lua has none, and Zeno's own refusals do.
pub fn ended(text: &str) -> String {
    let text = text.trim_end();
    let last = text.trim_end_matches(['"', '\'', '`', ')', ']', '”', '’']);
    let is_ended = text.is_empty() || last.ends_with(['.', '!', '?', '…']);
    if is_ended { text.to_string() } else { format!("{text}.") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_stop_is_added_only_where_a_sentence_has_none() {
        for (text, whole) in [
            ("module `init` requires itself", "module `init` requires itself."),
            ("connection refused\n", "connection refused."),
            ("not found (os error 2)", "not found (os error 2)."),
            ("It ran too long.", "It ran too long."),
            ("It said \"stop.\"", "It said \"stop.\""),
            ("Is it running?", "Is it running?"),
            ("still waiting…", "still waiting…"),
            ("", ""),
        ] {
            assert_eq!(ended(text), whole);
        }
    }
}
