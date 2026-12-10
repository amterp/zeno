//! What an agent says about itself: its context, its sub-agents, its model, its model's effort
//! and its cost, what it is
//! waiting on, and whatever else its harness passes on (`PaneRequest.Report`).
//!
//! The daemon keeps these on the pane's record because the view is a function of the daemon's
//! state: they survive the app quitting, and reach a window from a devenv with nothing else in
//! between. They are what the agent says, bounded, never what the daemon read off its screen.

use std::path::{Component, Path, PathBuf};

use muster_daemon_proto as proto;
use proto::pane_request::Report;
use proto::pane_request::report::ContextTokensUpdate;

const MODEL_BYTES: usize = 128;
const EFFORT_BYTES: usize = 32;
const OTHER_KEYS: usize = 16;
const KEY_BYTES: usize = 64;
const VALUE_BYTES: usize = 256;
const SESSION_NAME_BYTES: usize = 128;
const PATH_BYTES: usize = 4096;
/// The most senders one wait can end on.
pub(crate) const WAIT_SENDERS: usize = 32;

/// Refuses a process to wait on with no wait for its exit to end, or one that names no process.
fn process_fits(waiting: Option<&str>, pid: Option<u32>) -> Result<(), String> {
    let Some(pid) = pid else { return Ok(()) };
    if waiting.is_none_or(str::is_empty) {
        return Err("waiting_until_exits needs the wait it ends, in waiting".to_string());
    }
    if pid == 0 {
        return Err("waiting_until_exits is 0, which names no process".to_string());
    }
    Ok(())
}

/// Refuses a deadline with no wait to end, or of no time at all.
fn deadline_fits(waiting: Option<&str>, after_ms: Option<u64>) -> Result<(), String> {
    let Some(after_ms) = after_ms else { return Ok(()) };
    if waiting.is_none_or(str::is_empty) {
        return Err("waiting_deadline_after_ms needs the wait it ends, in waiting".to_string());
    }
    if after_ms == 0 {
        return Err("waiting_deadline_after_ms is 0, which is no time to wait".to_string());
    }
    Ok(())
}

/// The pane's facts after `report`, or why the report is refused. None when nothing is known.
pub(crate) fn apply(
    current: Option<&proto::AgentFacts>,
    mut report: Report,
) -> Result<Option<proto::AgentFacts>, String> {
    let subagent = report.subagent();
    let senders = wait_senders(&mut report);
    let mut facts = if report.clear {
        proto::AgentFacts::default()
    } else {
        current.cloned().unwrap_or_default()
    };
    if let Some(context_used) = report.context_used {
        if !(0.0..=100.0).contains(&context_used) {
            return Err(format!("context_used is {context_used}, and must be 0 to 100"));
        }
        facts.context_used = Some(context_used);
    }
    match report.context_tokens_update {
        Some(ContextTokensUpdate::ContextTokens(tokens)) => facts.context_tokens = Some(tokens),
        Some(ContextTokensUpdate::ClearContextTokens(_)) => facts.context_tokens = None,
        None => {}
    }
    if let Some(window) = report.context_window_tokens {
        if window == 0 {
            return Err("context_window_tokens is 0, and a context window holds tokens".to_string());
        }
        facts.context_window_tokens = Some(window);
    }
    // Empty, as for any other fact, removes it.
    if let Some(model) = report.model {
        text("model", &model, MODEL_BYTES)?;
        facts.model = Some(model).filter(|model| !model.is_empty());
    }
    if let Some(effort) = report.effort {
        text("effort", &effort, EFFORT_BYTES)?;
        facts.effort = Some(effort).filter(|effort| !effort.is_empty());
    }
    if let Some(cost_usd) = report.cost_usd {
        if !cost_usd.is_finite() || cost_usd < 0.0 {
            return Err(format!("cost_usd is {cost_usd}, and must be a sum not below zero"));
        }
        facts.cost_usd = Some(cost_usd);
    }
    process_fits(report.waiting.as_deref(), report.waiting_until_exits)?;
    if !senders.is_empty() {
        if report.waiting.as_deref().is_none_or(str::is_empty) {
            return Err(
                "waiting_until_messages_from needs the wait it ends, in waiting".to_string()
            );
        }
        if senders.len() > WAIT_SENDERS {
            return Err(format!(
                "a wait names {} senders, and may name at most {WAIT_SENDERS}",
                senders.len()
            ));
        }
        for sender in &senders {
            text("waiting_until_messages_from", sender, VALUE_BYTES)?;
        }
        if senders.iter().any(|sender| sender.trim().is_empty())
            || report.waiting_until_exits.is_some()
        {
            return Err("a wait needs nonempty senders or one process, not both".to_string());
        }
    }
    deadline_fits(report.waiting.as_deref(), report.waiting_deadline_after_ms)?;
    if let Some(waiting) = report.waiting {
        text("waiting", &waiting, VALUE_BYTES)?;
        facts.waiting = Some(waiting).filter(|waiting| !waiting.is_empty());
        facts.waiting_deadline_ms = report
            .waiting_deadline_after_ms
            .map(|after_ms| crate::clock::now_ms().saturating_add(after_ms));
        facts.waiting_until_exits = report.waiting_until_exits;
        facts.waiting_until_message_from = None;
        facts.waiting_until_messages_from = senders;
    }
    match subagent {
        proto::SubagentChange::Started => facts.subagents = facts.subagents.saturating_add(1),
        proto::SubagentChange::Stopped => facts.subagents = facts.subagents.saturating_sub(1),
        proto::SubagentChange::None => {}
    }
    for (key, value) in report.facts {
        if key.is_empty() {
            return Err("a fact needs a name".to_string());
        }
        text("a fact's name", &key, KEY_BYTES)?;
        if value.is_empty() {
            facts.other.remove(&key);
            continue;
        }
        text(&format!("fact {key}"), &value, VALUE_BYTES)?;
        facts.other.insert(key, value);
    }
    if facts.other.len() > OTHER_KEYS {
        return Err(format!(
            "a pane holds at most {OTHER_KEYS} other facts, and this would make {}",
            facts.other.len()
        ));
    }
    Ok((facts != proto::AgentFacts::default()).then_some(facts))
}

/// Why a session's name, as an agent reports it, is refused, if it is: it is held to a fact's
/// bounds, though the pane's name carries it rather than its facts.
pub(crate) fn session_name(name: &str) -> Result<(), String> {
    text("session_name", name, SESSION_NAME_BYTES)
}

/// Why a session's id, as an agent reports it, is refused, if it is. It is handed to a command
/// as an argument of its own, so it only has to be short and hold nothing a terminal acts on.
pub(crate) fn session_id(id: &str) -> Result<(), String> {
    text("session_id", id, SESSION_NAME_BYTES)
}

pub(crate) fn session_transcript(
    mut transcript: proto::SessionTranscript,
    session: Option<&str>,
    cwd: &str,
) -> Option<proto::SessionTranscript> {
    if transcript.session_id.is_empty()
        || session != Some(transcript.session_id.as_str())
        || !absolute_path(&transcript.path)
        || !transcript_directory_matches(&transcript.directory, cwd)
    {
        return None;
    }
    transcript.directory = Path::new(&transcript.directory)
        .components()
        .collect::<PathBuf>()
        .into_os_string()
        .into_string()
        .ok()?;
    Some(transcript)
}

pub(crate) fn transcript_directory_matches(directory: &str, cwd: &str) -> bool {
    absolute_path(directory)
        && Path::new(directory) == Path::new(cwd)
        && !Path::new(directory).components().any(|part| part == Component::ParentDir)
}

fn absolute_path(path: &str) -> bool {
    path.len() <= PATH_BYTES && !path.contains('\0') && Path::new(path).is_absolute()
}

fn text(what: &str, text: &str, most: usize) -> Result<(), String> {
    if text.len() > most {
        return Err(format!("{what} is {} bytes, and may be at most {most}", text.len()));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{what} holds a control character"));
    }
    Ok(())
}

/// The senders `report` waits on, from both its list and the single sender a client before
/// protocol 1.21 sends, without repeats.
pub(crate) fn wait_senders(report: &mut Report) -> Vec<String> {
    let mut senders = std::mem::take(&mut report.waiting_until_messages_from);
    senders.extend(report.waiting_until_message_from.take());
    let mut seen = std::collections::HashSet::new();
    senders.retain(|sender| seen.insert(sender.clone()));
    senders
}

/// Moves the single sender a daemon before protocol 1.21 kept into the list this one keeps.
pub(crate) fn adopt_wait_sender(facts: &mut proto::AgentFacts) {
    if let Some(sender) = facts.waiting_until_message_from.take()
        && !facts.waiting_until_messages_from.contains(&sender)
    {
        facts.waiting_until_messages_from.push(sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report { pane: "p1".to_string(), ..Report::default() }
    }

    fn applied(current: Option<&proto::AgentFacts>, report: Report) -> proto::AgentFacts {
        apply(current, report).expect("a valid report").expect("something known")
    }

    #[test]
    fn the_transcript_and_directory_have_to_belong_to_the_reported_session() {
        let said = proto::SessionTranscript {
            session_id: "s1".into(),
            path: "/transcripts/session.jsonl".into(),
            directory: "/repo/./work/".into(),
        };
        assert_eq!(
            session_transcript(said.clone(), Some("s1"), "/repo/work").unwrap().directory,
            "/repo/work"
        );
        assert!(session_transcript(said.clone(), Some("s2"), "/repo/work").is_none());
        let ambiguous = proto::SessionTranscript { directory: "/repo/link/../work".into(), ..said };
        assert!(session_transcript(ambiguous, Some("s1"), "/repo/link/../work").is_none());
    }

    #[test]
    fn what_an_agent_waits_on_is_set_bounded_and_cleared_by_an_empty_one() {
        let waiting = applied(None, Report { waiting: Some("the full gate".into()), ..report() });
        assert_eq!(waiting.waiting.as_deref(), Some("the full gate"));
        let cleared = apply(Some(&waiting), Report { waiting: Some(String::new()), ..report() });
        assert_eq!(cleared, Ok(None));
        let long = Report { waiting: Some("x".repeat(VALUE_BYTES + 1)), ..report() };
        assert!(apply(None, long).unwrap_err().contains("waiting"));
    }

    #[test]
    fn a_wait_ends_with_a_process_only_when_declared_with_it() {
        let until = |waiting: &str, pid| Report {
            waiting: Some(waiting.into()),
            waiting_until_exits: pid,
            ..report()
        };
        let on_pid = applied(None, until("the full gate", Some(4242)));
        assert_eq!(on_pid.waiting_until_exits, Some(4242));
        let plain = applied(Some(&on_pid), until("a review", None));
        assert_eq!(plain.waiting_until_exits, None, "declared again, without a process");
        assert_eq!(apply(Some(&on_pid), until("", None)), Ok(None), "cleared with its process");

        assert!(apply(None, until("", Some(4242))).unwrap_err().contains("needs the wait"));
        let alone = Report { waiting_until_exits: Some(4242), ..report() };
        assert!(apply(None, alone).unwrap_err().contains("needs the wait"));
        assert!(apply(None, until("x", Some(0))).unwrap_err().contains("no process"));
    }

    #[test]
    fn a_report_replaces_what_it_names_and_keeps_the_rest() {
        let first = applied(
            None,
            Report {
                context_used: Some(12.5),
                context_tokens_update: Some(ContextTokensUpdate::ContextTokens(42_000)),
                model: Some("Opus".into()),
                ..report()
            },
        );
        let second = applied(Some(&first), Report { cost_usd: Some(0.42), ..report() });
        assert_eq!(second.context_used, Some(12.5));
        assert_eq!(second.context_tokens, Some(42_000));
        assert_eq!(second.model.as_deref(), Some("Opus"));
        assert_eq!(second.cost_usd, Some(0.42));
        let zero = applied(
            Some(&second),
            Report {
                context_tokens_update: Some(ContextTokensUpdate::ContextTokens(0)),
                ..report()
            },
        );
        assert_eq!(zero.context_tokens, Some(0));
        let no_count = applied(
            Some(&zero),
            Report {
                context_tokens_update: Some(ContextTokensUpdate::ClearContextTokens(
                    proto::pane_request::report::ClearContextTokens {},
                )),
                ..report()
            },
        );
        assert_eq!(no_count.context_tokens, None);
        assert_eq!(no_count.context_used, Some(12.5));
        assert_eq!(no_count.model.as_deref(), Some("Opus"));
        let cleared = apply(Some(&no_count), Report { clear: true, ..report() });
        assert_eq!(cleared, Ok(None), "cleared, the pane knows nothing");
    }

    #[test]
    fn a_context_window_is_kept_until_another_is_reported_and_is_never_empty() {
        let window = |tokens| Report { context_window_tokens: Some(tokens), ..report() };
        let first = applied(None, window(200_000));
        let later = applied(Some(&first), Report { context_used: Some(10.0), ..report() });
        assert_eq!(later.context_window_tokens, Some(200_000));
        assert_eq!(applied(Some(&later), window(1_000_000)).context_window_tokens, Some(1_000_000));
        assert!(apply(Some(&later), window(0)).unwrap_err().contains("context_window_tokens"));
        assert_eq!(apply(Some(&later), Report { clear: true, ..report() }), Ok(None));
    }

    #[test]
    fn sub_agents_are_counted_from_their_starts_and_stops_and_never_below_none() {
        let started = |facts: Option<&proto::AgentFacts>, change: proto::SubagentChange| {
            apply(facts, Report { subagent: change.into(), ..report() }).unwrap()
        };
        let one = started(None, proto::SubagentChange::Started);
        let two = started(one.as_ref(), proto::SubagentChange::Started);
        let back = started(two.as_ref(), proto::SubagentChange::Stopped);
        assert_eq!(back.as_ref().map(|facts| facts.subagents), Some(1));
        let none = started(back.as_ref(), proto::SubagentChange::Stopped);
        assert_eq!(started(none.as_ref(), proto::SubagentChange::Stopped), None);
    }

    #[test]
    fn an_empty_model_clears_the_model() {
        let set =
            applied(None, Report { model: Some("Opus".into()), cost_usd: Some(1.0), ..report() });
        let cleared = applied(Some(&set), Report { model: Some(String::new()), ..report() });
        assert_eq!((cleared.model, cleared.cost_usd), (None, Some(1.0)));
    }

    #[test]
    fn an_effort_is_kept_beside_the_model_until_an_empty_one_clears_it() {
        let both = Report { model: Some("Opus".into()), effort: Some("high".into()), ..report() };
        let set = applied(None, both);
        let model_alone = applied(Some(&set), Report { model: Some("Opus".into()), ..report() });
        let cleared = applied(Some(&set), Report { effort: Some(String::new()), ..report() });
        assert_eq!(model_alone.effort.as_deref(), Some("high"));
        assert_eq!((cleared.model.as_deref(), cleared.effort), (Some("Opus"), None));
    }

    #[test]
    fn other_facts_are_set_and_removed_by_name() {
        let set = applied(
            None,
            Report { facts: [("branch".to_string(), "main".to_string())].into(), ..report() },
        );
        assert_eq!(set.other.get("branch").map(String::as_str), Some("main"));
        let removed = apply(
            Some(&set),
            Report { facts: [("branch".to_string(), String::new())].into(), ..report() },
        );
        assert_eq!(removed, Ok(None));
    }

    #[test]
    fn a_report_out_of_bounds_is_refused_whole() {
        let refused = |report: Report| apply(None, report).expect_err("out of bounds");
        refused(Report { context_used: Some(101.0), ..report() });
        refused(Report { context_used: Some(f32::NAN), ..report() });
        refused(Report { cost_usd: Some(-1.0), ..report() });
        refused(Report { model: Some("m".repeat(MODEL_BYTES + 1)), ..report() });
        refused(Report { model: Some("tab\there".into()), ..report() });
        refused(Report { effort: Some("e".repeat(EFFORT_BYTES + 1)), ..report() });
        refused(Report { facts: [(String::new(), "v".into())].into(), ..report() });
        refused(Report { facts: [("k".into(), "v".repeat(VALUE_BYTES + 1))].into(), ..report() });
        let many = (0..=OTHER_KEYS).map(|key| (format!("k{key}"), "v".to_string())).collect();
        refused(Report { facts: many, ..report() });
        let partly = Report { model: Some("fine".into()), context_used: Some(-5.0), ..report() };
        assert!(apply(None, partly).is_err(), "nothing of a refused report is kept");
    }
}
