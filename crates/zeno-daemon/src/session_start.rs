//! `zeno-daemon session-start`: what a harness's session-start hook tells the agent about Zeno.
//!
//! The text ships inside the daemon rather than in each adapter's plugin, because a harness keeps
//! its own copy of a plugin until somebody refreshes it, and a copy describing an older Zeno
//! teaches verbs this one may have changed. `$ZENO_DAEMON` is the daemon that owns the pane, so
//! the agent hears about the Zeno it is actually running under, on an SSH machine too.

use std::process::ExitCode;

const TEXT: &str = include_str!("session_start.md");

/// Set to `0`, `off`, `false` or `no` to have the hook print nothing. An environment variable
/// rather than a setting pushed from `config.toml`, so that it can be set per harness in that
/// harness's own environment settings, and so the hook needs no answer from the daemon.
pub(crate) const OPT_OUT: &str = "ZENO_SESSION_START";

const USAGE: &str = "usage: zeno-daemon session-start\n\n\
    Prints what an agent starting in this pane should know about Zeno: its callsign and the \
    verbs worth reaching for, as Markdown, for a harness's session-start hook to add to the \
    agent's context. Prints nothing outside a Zeno pane ($ZENO_PANE unset), or when \
    ZENO_SESSION_START is 0, off, false or no.";

pub(crate) fn run(arguments: impl Iterator<Item = String>) -> ExitCode {
    if let Some(argument) = arguments.into_iter().next() {
        if argument == "--help" || argument == "-h" {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        eprintln!("zeno-daemon session-start: {argument} is not an option\n{USAGE}");
        return ExitCode::from(2);
    }
    if let Some(text) = brief(|name| std::env::var(name).ok()) {
        print!("{text}");
    }
    ExitCode::SUCCESS
}

/// The text for the pane the environment names, or none when there is nothing to say.
fn brief(environment: impl Fn(&str) -> Option<String>) -> Option<String> {
    let pane = environment("ZENO_PANE").filter(|pane| !pane.is_empty())?;
    let opted_out = environment(OPT_OUT).is_some_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    });
    if opted_out {
        return None;
    }
    // A pane made by a daemon older than callsigns has none; its id still reaches it.
    let callsign = environment("ZENO_CALLSIGN")
        .filter(|callsign| !callsign.is_empty())
        .unwrap_or(pane.clone());
    Some(TEXT.replace("{callsign}", &callsign).replace("{pane}", &pane))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn brief_in(pairs: &[(&str, &str)]) -> Option<String> {
        let environment: HashMap<String, String> =
            pairs.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
        brief(|name| environment.get(name).cloned())
    }

    #[test]
    fn a_pane_hears_its_callsign_and_id() {
        let text = brief_in(&[("ZENO_PANE", "p1abc"), ("ZENO_CALLSIGN", "otter")]).unwrap();
        assert!(text.contains("callsign `otter`, id `p1abc`"), "{text}");
        assert!(!text.contains('{'), "a placeholder was left in: {text}");
    }

    #[test]
    fn outside_a_pane_there_is_nothing_to_say() {
        assert_eq!(brief_in(&[]), None);
        assert_eq!(brief_in(&[("ZENO_PANE", ""), ("ZENO_CALLSIGN", "otter")]), None);
    }

    #[test]
    fn a_pane_without_a_callsign_is_called_by_its_id() {
        let text = brief_in(&[("ZENO_PANE", "p1abc")]).unwrap();
        assert!(text.contains("callsign `p1abc`, id `p1abc`"), "{text}");
    }

    #[test]
    fn the_opt_out_silences_it_and_anything_else_leaves_it_on() {
        for off in ["0", "off", "OFF", "false", "no", " no "] {
            assert_eq!(brief_in(&[("ZENO_PANE", "p1"), (OPT_OUT, off)]), None, "{off:?}");
        }
        for on in ["1", "on", "", "yes"] {
            assert!(brief_in(&[("ZENO_PANE", "p1"), (OPT_OUT, on)]).is_some(), "{on:?}");
        }
    }

    /// Every harness adds this to a model's context at every session start, so its size is paid
    /// for in every session anybody runs.
    #[test]
    fn it_stays_short() {
        assert!(TEXT.len() < 3_000, "the session-start text is {} bytes", TEXT.len());
    }
}
