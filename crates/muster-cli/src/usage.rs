//! Recording that a command ran (`[telemetry]`), by its name and the flags it was given and never
//! by anything typed after them.
//!
//! Only the process's own entry point calls this, so a test that runs a command in process
//! records nothing. A plugin's command is left to the daemon that runs it, which knows the names
//! the plugin declared.

use std::collections::BTreeMap;
use std::time::Duration;

use muster_core::diagnostics::clock;
use muster_core::telemetry::event::{
    Caller, CommandRef, CommandWord, FlagName, MOST_NAMES, MintedPaneId,
};
use muster_core::telemetry::{Envelope, Files, Role, TelemetryEvent, append_once};
use muster_daemon_proto::install;

use crate::{args, daemon, environment};

/// Set by several harnesses in the environment of what they run, to their own name.
const AGENT: &str = "AI_AGENT";

/// What clap exits with for a command line it cannot read.
const UNREADABLE: i32 = 2;

/// Records one finished command beside this machine's daemon. A machine whose daemon keeps no
/// usage records gets none, and a record that cannot be written is dropped in silence: the
/// command it describes has already answered.
pub fn record(argv: &[String], environment: &BTreeMap<String, String>, exit: i32, took: Duration) {
    let Some(socket) = daemon::socket(environment) else { return };
    let files = Files::new(&install::telemetry_directory(&socket), Role::Cli, install::INSTALL);
    if !files.directory().is_dir() || files.is_disabled() {
        return;
    }
    if let Some(event) = event(argv, environment, exit, took) {
        let now_ms = u64::try_from(clock::wall_clock_millis()).unwrap_or_default();
        let _ = append_once(&files, &Envelope::new(now_ms, event));
    }
}

fn event(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    exit: i32,
    took: Duration,
) -> Option<TelemetryEvent> {
    let Ran { command, flag_names, usage_error } = ran(argv, environment, exit)?;
    let set = |name: &str| environment.get(name).filter(|value| !value.is_empty());
    let pane = set(environment::PANE_NAME);
    Some(TelemetryEvent::CliCommand {
        blocking: waits(&command, &flag_names),
        command,
        flag_names,
        usage_error,
        in_pane: pane.is_some(),
        pane_id: pane.and_then(|pane| MintedPaneId::new(pane)),
        caller: if set(AGENT).is_some() { Caller::Agent } else { Caller::Unknown },
        harness: None,
        exit_code: exit,
        duration_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
    })
}

struct Ran {
    command: CommandRef,
    flag_names: Vec<FlagName>,
    usage_error: bool,
}

/// What a command line asked for, in names the grammar declares. None for a plugin's command,
/// whose name is whatever was typed.
fn ran(argv: &[String], environment: &BTreeMap<String, String>, exit: i32) -> Option<Ran> {
    let mut grammar = args::grammar();
    let words = std::iter::once("muster").chain(argv.iter().map(String::as_str));
    let (matches, usage_error) = match grammar.try_get_matches_from_mut(words) {
        Ok(matches) => {
            grammar.find_subcommand(matches.subcommand_name()?)?;
            // Some lines clap reads are refused by a rule of Muster's own. The status alone does
            // not tell, since `action run` exits with whatever the plugin's action did.
            let refused = exit == UNREADABLE
                && matches!(args::parse(argv, environment, None), Err(args::Failure::Usage(_)));
            (Some(matches).filter(|_| !refused), refused)
        }
        Err(error) => (None, error.use_stderr()),
    };
    let Some(matches) = matches else {
        // Any word but the first may be a value, so only the first is compared.
        let declared = argv.first().and_then(|word| grammar.find_subcommand(word));
        let path = declared.and_then(|command| CommandWord::new(command.get_name()));
        return Some(Ran {
            command: path.map_or(CommandRef::Unknown, |word| CommandRef::Core { path: vec![word] }),
            flag_names: Vec::new(),
            usage_error,
        });
    };

    let mut path = Vec::new();
    let mut flag_names: Vec<FlagName> = Vec::new();
    let (mut command, mut matches) = (&grammar, &matches);
    loop {
        let given = command.get_arguments().filter(|argument| {
            !argument.is_positional()
                && matches.value_source(argument.get_id().as_str())
                    == Some(clap::parser::ValueSource::CommandLine)
        });
        for name in given.filter_map(|argument| FlagName::new(argument.get_long()?)) {
            // A global flag is found again at every level.
            if !flag_names.contains(&name) && flag_names.len() < MOST_NAMES {
                flag_names.push(name);
            }
        }
        let Some((name, inner)) = matches.subcommand() else { break };
        command = command.find_subcommand(name)?;
        path.push(CommandWord::new(command.get_name())?);
        matches = inner;
    }
    Some(Ran { command: CommandRef::Core { path }, flag_names, usage_error: false })
}

/// Whether a command waits for something to happen, so that how long it ran says nothing of
/// Muster.
fn waits(command: &CommandRef, flag_names: &[FlagName]) -> bool {
    let CommandRef::Core { path } = command else { return false };
    let path: Vec<&str> = path.iter().map(CommandWord::as_str).collect();
    matches!(path[..], ["pane" | "msg", "wait"] | ["events"])
        || flag_names.iter().any(|flag| matches!(flag.as_str(), "follow" | "watch"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(argv: &[&str], environment: &[(&str, &str)], exit: i32) -> Option<String> {
        let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
        let environment =
            environment.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        let event = event(&argv, &environment, exit, Duration::from_millis(7))?;
        Some(serde_json::to_string(&event).unwrap())
    }

    /// The command, the flags, and whether it was a usage error and a wait.
    fn said(argv: &[&str], exit: i32) -> (String, Vec<String>, bool, bool) {
        let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
        let Some(TelemetryEvent::CliCommand { command, flag_names, usage_error, blocking, .. }) =
            event(&argv, &BTreeMap::new(), exit, Duration::ZERO)
        else {
            panic!("{argv:?} was not recorded");
        };
        let command = match command {
            CommandRef::Core { path } => {
                path.iter().map(CommandWord::as_str).collect::<Vec<_>>().join(" ")
            }
            other => format!("{other:?}"),
        };
        let flags = flag_names.iter().map(ToString::to_string).collect();
        (command, flags, usage_error, blocking)
    }

    #[test]
    fn a_line_names_the_command_and_its_flags_and_holds_no_value() {
        let secrets = ["hunter2", "/Users/someone/plan.md", "--token=abc", "Fix the login page"];
        let [word, path, token, sentence] = secrets;
        for argv in [
            vec!["pane", "send", "--pane", word, "--enter", "--", token],
            vec!["pane", "new", &format!("--run={sentence}"), "--cwd", path, "--down"],
            vec!["msg", "post", "--to", word, "--file", path],
            vec!["canvas", "open", path, "--title", sentence],
            vec!["open", "https://example.com/hunter2"],
            vec!["pane", "rename", "--pane", word, sentence],
            vec!["pane", word, path],
            vec!["pane", "new", "--hunter2", sentence],
        ] {
            for exit in [0, 1, 2] {
                let line = line(&argv, &[], exit).unwrap();
                for secret in secrets.iter().chain(&["hunter2", "abc", "example.com"]) {
                    assert!(!line.contains(secret), "{argv:?}: {line}");
                }
            }
        }
    }

    #[test]
    fn flags_are_named_as_declared_and_once() {
        assert_eq!(
            said(&["--json", "pane", "new", "--run=ls", "--down", "--json"], 0).1,
            ["json", "down", "run"].map(String::from)
        );
        let (command, flags, ..) = said(&["plugin", "logs", "wake", "-n", "5"], 0);
        assert_eq!((command.as_str(), flags), ("plugin logs", vec!["lines".to_string()]));
        assert_eq!(said(&["window"], 0).1, Vec::<String>::new(), "a default was not typed");
    }

    #[test]
    fn a_command_line_that_does_not_read_names_at_most_a_declared_first_word() {
        let refused = |command: &str| (command.to_string(), Vec::new(), true, false);
        assert_eq!(said(&["pane", "new", "--down", "--bogus"], 2), refused("pane"));
        assert_eq!(said(&["pane", "hunter2"], 2), refused("pane"));
        assert_eq!(said(&["--hunter2"], 2), refused("Unknown"));
        assert_eq!(said(&[], 2), refused("Unknown"));
        // Read by clap, and refused by a rule Muster keeps of its own.
        assert_eq!(said(&["pane", "send"], 2), refused("pane"));
        let asked = ("pane".to_string(), Vec::new(), false, false);
        assert_eq!(said(&["pane", "new", "--help"], 0), asked, "asking for help is no mistake");
    }

    #[test]
    fn a_word_this_grammar_does_not_declare_is_left_to_the_daemon() {
        for exit in [0, 2] {
            assert_eq!(line(&["hunter2", "--secret", "x"], &[], exit), None);
        }
    }

    #[test]
    fn an_action_that_ends_with_the_status_of_a_usage_error_was_not_one() {
        let (command, flags, usage_error, _) =
            said(&["action", "run", "fixture.greet", "--pane", "otter"], 2);
        assert_eq!((command.as_str(), usage_error), ("action run", false));
        assert_eq!(flags, ["pane"]);
    }

    #[test]
    fn a_command_that_waits_says_so() {
        for argv in [
            &["pane", "wait", "--pane", "otter", "--until", "idle"][..],
            &["msg", "wait"],
            &["events"],
            &["window", "--watch"],
            &["plugin", "logs", "wake", "--follow"],
        ] {
            assert!(said(argv, 0).3, "{argv:?}");
        }
        assert!(!said(&["window"], 0).3);
    }

    #[test]
    fn the_environment_says_whose_pane_it_was_and_not_which_agent() {
        let line = |environment: &[_]| line(&["window"], environment, 0).unwrap();
        let in_a_pane = line(&[("MUSTER_PANE", "p1w3r07bsd"), ("AI_AGENT", "hunter2")]);
        assert!(in_a_pane.contains(r#""in_pane":true,"pane_id":"p1w3r07bsd","caller":"agent","#));
        assert!(!in_a_pane.contains("hunter2"));
        assert!(line(&[]).contains(r#""in_pane":false,"caller":"unknown","#));
        let unminted = line(&[("MUSTER_PANE", "my secret pane")]);
        assert!(unminted.contains(r#""in_pane":true,"caller""#), "{unminted}");
    }

    /// A name that does not read as one is dropped, so a long one would go missing in silence.
    #[test]
    fn every_command_and_flag_declared_can_be_named() {
        fn walk(command: &clap::Command) {
            for flag in command.get_arguments().filter_map(clap::Arg::get_long) {
                assert!(FlagName::new(flag).is_some(), "--{flag}");
            }
            for inner in command.get_subcommands() {
                assert!(CommandWord::new(inner.get_name()).is_some(), "{}", inner.get_name());
                walk(inner);
            }
        }
        walk(&args::grammar());
    }
}
