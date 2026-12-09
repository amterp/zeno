//! `muster plugin logs`: what plugins logged, read by each daemon from its own log file and
//! then, with `--follow`, from its log as it is written.
//!
//! The daemon reads the file rather than this command, because a daemon on another machine
//! keeps its log there, and because the records it holds for a follower are only its last
//! thousand, which a busy daemon writes in minutes.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;

use muster_daemon_proto::{self as daemon_proto, ConnectionKind, connection};
use serde_json::{Map, Value};

use super::{Target, resolve_daemon, targets};
use crate::args::PluginLogs;
use crate::{Trouble, daemon};

/// The fields every record has, which the text form leaves out or shows in its own place.
const SHOWN_APART: [&str; 8] =
    ["time", "mono_ns", "level", "process", "pid", "event", "plugin", "source"];

/// Prints what each daemon logged about the plugin, oldest first, and with `--follow` each new
/// record as it is written. Exits 0 when any daemon answered.
pub(super) fn run(
    asked: &PluginLogs,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let targets = match &asked.daemon {
        Some(named) => resolve_daemon(Some(named), None, false, environment).map(|one| vec![one]),
        None => targets(environment),
    };
    let targets = match targets {
        Ok(targets) => targets,
        Err(trouble) => return crate::report(&trouble, json, errors),
    };
    let prefixed = targets.len() > 1;
    let mut answered = Vec::new();
    for target in targets {
        // Followed before the files are read: a record written after the follow starts reaches
        // the stream even if it is not yet in the files when `history` reads them.
        let mut following = match asked.follow.then(|| start_following(&target)).transpose() {
            Ok(following) => following,
            Err(trouble) => {
                let _ = writeln!(errors, "muster: {}: {}", target.machine, trouble.detail());
                continue;
            }
        };
        match history(&target, asked) {
            Ok(lines) => {
                if lines.is_empty() && !json && !asked.follow {
                    let said = nothing_from(&target, asked.name.as_deref());
                    if let Some(code) = written(out, errors, &said) {
                        return code;
                    }
                }
                for line in &lines {
                    if let Some(code) = written(out, errors, &shown(line, &target, prefixed, json))
                    {
                        return code;
                    }
                }
                if let Some(live) = &mut following
                    && let Err(trouble) = sync_after_history(&target, live, &lines, asked.lines)
                {
                    let _ = writeln!(
                        errors,
                        "muster: stopped following the log of {}: {}",
                        target.machine,
                        trouble.detail()
                    );
                    following = None;
                }
                answered.push((target, following));
            }
            Err(trouble) => {
                let _ = writeln!(errors, "muster: {}: {}", target.machine, trouble.detail());
            }
        }
    }
    if answered.is_empty() {
        return 1;
    }
    if !asked.follow {
        return 0;
    }
    let following =
        answered.into_iter().filter_map(|(target, following)| Some((target, following?))).collect();
    follow(following, asked, prefixed, json, out, errors)
}

/// Writes one line and flushes it. None when it was written, else the exit code: 0 once the
/// reader has gone, as `head` does, and 1 when the output failed otherwise.
fn written(out: &mut impl Write, errors: &mut impl Write, line: &str) -> Option<i32> {
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => None,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Some(0),
        Err(error) => {
            let _ = writeln!(errors, "muster: could not write the log: {error}");
            Some(1)
        }
    }
}

fn nothing_from(target: &Target, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("No records of `{name}` in the log of {}.", target.machine),
        None => format!("No plugin's records in the log of {}.", target.machine),
    }
}

/// The newest records the daemon at `target` holds in its log's files about the plugin.
fn history(target: &Target, asked: &PluginLogs) -> Result<Vec<String>, Trouble> {
    use daemon_proto::session_request::{ReadPluginLog, Request};
    let request = Request::ReadPluginLog(ReadPluginLog {
        name: asked.name.clone().unwrap_or_default(),
        level: asked.level.clone().unwrap_or_default(),
        last: asked.lines,
    });
    let answer = super::ask_since(
        target,
        request,
        daemon_proto::version::PLUGIN_LOGS,
        "read a plugin's log",
    )?;
    match (answer.outcome(), answer.detail) {
        (daemon_proto::Outcome::Done, Some(daemon_proto::answer::Detail::PluginLog(log))) => {
            Ok(log.lines)
        }
        (daemon_proto::Outcome::Done, other) => Err(Trouble::Refused(format!(
            "the daemon answered with {other:?} rather than its log. That is a bug in the daemon."
        ))),
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

/// What one daemon's follower thread tells the thread printing.
enum Heard {
    Line(String),
    Gone(String),
}

/// A daemon's log followed from a known record number.
struct Following {
    stream: UnixStream,
    newest: u64,
    /// Records written after `newest` that arrived before a `FollowLog` answer.
    early: Vec<(u64, String)>,
}

/// Sends a `FollowLog` with `after = u64::MAX` so the daemon replays nothing from its buffer and
/// returns its current newest record number, along with every live `LogLine` that arrived ahead
/// of that answer.
fn follow_from_now(
    stream: &mut UnixStream,
    socket: &Path,
    request_id: u64,
) -> Result<(u64, Vec<(u64, String)>), Trouble> {
    use daemon_proto::control_message::Message;
    use daemon_proto::session_request::{FollowLog, Request};
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(Request::FollowLog(FollowLog { after: Some(u64::MAX) })),
    });
    let unreachable = |error: &dyn std::fmt::Display| {
        Trouble::Unreachable(format!("{}: {error}", socket.display()))
    };
    connection::send(stream, &daemon_proto::Request { id: request_id, service: Some(service) })
        .map_err(|error| unreachable(&error))?;
    let mut arrived: Vec<(u64, String)> = Vec::new();
    loop {
        let message = match connection::receive::<daemon_proto::ControlMessage>(stream) {
            Ok(Some(daemon_proto::ControlMessage { message: Some(message) })) => message,
            Ok(Some(_)) => continue,
            Ok(None) => return Err(unreachable(&"the daemon hung up before it answered")),
            Err(error) => return Err(unreachable(&error)),
        };
        match message {
            Message::Answer(answer) if answer.id == request_id => {
                let Some(daemon_proto::answer::Detail::Followed(followed)) = answer.detail else {
                    return Err(Trouble::Refused(answer.reason));
                };
                return Ok((followed.newest, arrived));
            }
            Message::LogLine(line) => arrived.push((line.number, line.line)),
            _ => {}
        }
    }
}

/// Asks the daemon at `target` to follow its log from now on, and waits for its answer.
fn start_following(target: &Target) -> Result<Following, Trouble> {
    let (mut stream, _) = daemon::connect_welcomed(&target.socket, ConnectionKind::Control)?;
    let (newest, arrived) = follow_from_now(&mut stream, &target.socket, 1)?;
    let early = arrived.into_iter().filter(|(number, _)| *number > newest).collect();
    Ok(Following { stream, newest, early })
}

/// Places a second `FollowLog` barrier after `history` finishes so every record that `history`
/// could have observed on disk has been delivered on `following.stream`, then advances
/// `following.newest` past the last printed history line.
fn sync_after_history(
    target: &Target,
    following: &mut Following,
    printed: &[String],
    requested_lines: u32,
) -> Result<(), Trouble> {
    let (synced_newest, arrived) = follow_from_now(&mut following.stream, &target.socket, 2)?;
    let mut between = std::mem::take(&mut following.early);
    between.extend(arrived.into_iter().filter(|(number, _)| *number > following.newest));
    let (newest, early) =
        advance_past_history(printed, between, following.newest, synced_newest, requested_lines);
    following.newest = newest;
    following.early = early;
    Ok(())
}

/// Advances the follower's watermark past whatever `history` printed so `--follow` never replays
/// an older record dropped by `--lines N` after the follow began.
fn advance_past_history(
    printed: &[String],
    between: Vec<(u64, String)>,
    newest_before: u64,
    synced_newest: u64,
    requested_lines: u32,
) -> (u64, Vec<(u64, String)>) {
    if requested_lines == 0 {
        let newest = newest_before.max(synced_newest);
        let after = between.into_iter().filter(|(number, _)| *number > newest).collect();
        return (newest, after);
    }
    if let Some(last) = printed.last()
        && let Some(position) =
            between.iter().rposition(|(number, line)| *number <= synced_newest && line == last)
    {
        let newest = between[position].0;
        let after =
            between.into_iter().skip(position + 1).filter(|(number, _)| *number > newest).collect();
        return (newest, after);
    }
    (newest_before, between)
}

/// Follows each daemon's log on a thread of its own, printing each new record about the plugin,
/// until interrupted, the output is closed, or every daemon has hung up.
fn follow(
    following: Vec<(Target, Following)>,
    asked: &PluginLogs,
    prefixed: bool,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let (heard, hearing) = mpsc::channel();
    for (target, following) in following {
        let (heard, asked) = (heard.clone(), asked.clone());
        std::thread::spawn(move || {
            follow_one(following, &asked, |line| {
                heard.send(Heard::Line(shown(&line, &target, prefixed, json))).is_ok()
            });
            let _ = heard.send(Heard::Gone(format!(
                "muster: stopped following the log of {}: hung up",
                target.machine
            )));
        });
    }
    drop(heard);
    while let Ok(heard) = hearing.recv() {
        match heard {
            Heard::Line(line) => {
                if let Some(code) = written(out, errors, &line) {
                    return code;
                }
            }
            Heard::Gone(said) => {
                let _ = writeln!(errors, "{said}");
            }
        }
    }
    1
}

/// Hands `print` each record about the plugin that `following` reads after `following.newest`,
/// until the daemon hangs up or `print` says stop.
fn follow_one(mut following: Following, asked: &PluginLogs, mut print: impl FnMut(String) -> bool) {
    use daemon_proto::control_message::Message;
    for (number, line) in std::mem::take(&mut following.early) {
        if number > following.newest {
            following.newest = number;
            if about(&line, asked) && !print(line) {
                return;
            }
        }
    }
    loop {
        let message =
            match connection::receive::<daemon_proto::ControlMessage>(&mut following.stream) {
                Ok(Some(daemon_proto::ControlMessage { message: Some(message) })) => message,
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return,
            };
        if let Message::LogLine(line) = message
            && line.number > following.newest
        {
            following.newest = line.number;
            if about(&line.line, asked) && !print(line.line) {
                return;
            }
        }
    }
}

/// Whether a record is one `asked` reads: about the plugin named, or any plugin, at the level
/// asked or above. The daemon applies the same test to its files.
fn about(line: &str, asked: &PluginLogs) -> bool {
    use muster_core::diagnostics::log::LogLevel;
    let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else { return false };
    let Some(plugin) = record.get("plugin").and_then(Value::as_str) else { return false };
    if asked.name.as_deref().is_some_and(|name| name != plugin) {
        return false;
    }
    let least = asked.level.as_deref().and_then(LogLevel::parse);
    let level = record.get("level").and_then(Value::as_str).and_then(LogLevel::parse);
    least.is_none_or(|least| level.is_some_and(|level| level >= least))
}

/// One record as printed: with `--json`, an object holding the machine and the daemon's socket,
/// as `muster plugin list --json` names them, and the record as written under `record`, where a
/// plugin's own fields cannot be mistaken for them; else a line of text.
fn shown(line: &str, target: &Target, prefixed: bool, json: bool) -> String {
    let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    if json {
        return serde_json::json!({
            "machine": target.machine,
            "daemon": target.socket.display().to_string(),
            "record": record,
        })
        .to_string();
    }
    let text = as_text(&record);
    if prefixed { format!("{}  {text}", target.machine) } else { text }
}

/// `<time> <level> <plugin> <event> key=value ...`, where a plugin's own event is shown without
/// the `plugin.<name>.` the daemon writes before it.
fn as_text(record: &Map<String, Value>) -> String {
    let field = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or_default();
    let plugin = field("plugin");
    let event = field("event");
    let event = event.strip_prefix(&format!("plugin.{plugin}.")).unwrap_or(event);
    let mut words = vec![field("time"), field("level"), plugin, event]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    for (key, value) in record.iter().filter(|(key, _)| !SHOWN_APART.contains(&key.as_str())) {
        let value = value.as_str().map_or_else(|| value.to_string(), str::to_string);
        let plain = !value.is_empty()
            && !value.chars().any(|c| c.is_whitespace() || c == '"' || c == '=' || c.is_control());
        let value = if plain { value } else { Value::from(value).to_string() };
        words.push(format!("{key}={value}"));
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(name: Option<&str>, level: Option<&str>) -> PluginLogs {
        PluginLogs {
            name: name.map(str::to_string),
            follow: false,
            level: level.map(str::to_string),
            daemon: None,
            lines: 100,
        }
    }

    const RECORD: &str = r#"{"time":"2026-12-09T05:41:02.123Z","mono_ns":"1","level":"warn","process":"daemon","pid":7,"event":"plugin.tidy.swept","n":"3","plugin":"tidy","source":"local","why":"too many panes"}"#;

    #[test]
    fn a_record_is_shown_with_the_plugins_own_event_and_its_fields() {
        let record = serde_json::from_str::<Map<String, Value>>(RECORD).unwrap();
        assert_eq!(
            as_text(&record),
            "2026-12-09T05:41:02.123Z warn tidy swept n=3 why=\"too many panes\""
        );
        let print =
            r#"{"time":"t","level":"info","event":"plugin.print","plugin":"tidy","text":"hi"}"#;
        let record = serde_json::from_str::<Map<String, Value>>(print).unwrap();
        assert_eq!(as_text(&record), "t info tidy plugin.print text=hi");
    }

    #[test]
    fn a_record_is_about_the_plugin_at_the_level_asked() {
        assert!(about(RECORD, &asked(Some("tidy"), None)));
        assert!(about(RECORD, &asked(None, Some("warn"))));
        assert!(!about(RECORD, &asked(Some("other"), None)));
        assert!(!about(RECORD, &asked(None, Some("error"))));
        assert!(!about(r#"{"level":"warn","event":"daemon.started"}"#, &asked(None, None)));
    }

    #[test]
    fn advance_past_history_drops_older_lines_clipped_by_lines_limit() {
        let between = vec![
            (8, "tick 8".to_string()),
            (9, "tick 9".to_string()),
            (10, "tick 10".to_string()),
            (11, "tick 11".to_string()),
        ];
        let (newest, early) = advance_past_history(&["tick 9".to_string()], between, 7, 10, 1);
        assert_eq!(newest, 9);
        assert_eq!(early, vec![(10, "tick 10".to_string()), (11, "tick 11".to_string())]);
    }

    #[test]
    fn advance_past_history_keeps_records_written_after_older_history() {
        let between = vec![(8, "tick 8".to_string()), (9, "tick 9".to_string())];
        let (newest, early) =
            advance_past_history(&["tick 7".to_string()], between.clone(), 7, 9, 1);
        assert_eq!(newest, 7);
        assert_eq!(early, between);
    }

    #[test]
    fn advance_past_history_keeps_records_written_after_empty_history() {
        let between = vec![(8, "tick 1".to_string())];
        let (newest, early) = advance_past_history(&[], between.clone(), 7, 8, 10);
        assert_eq!(newest, 7);
        assert_eq!(early, between);
    }

    #[test]
    fn advance_past_history_skips_startup_lines_when_zero_lines_asked() {
        let between = vec![(8, "tick 8".to_string()), (9, "tick 9".to_string())];
        let (newest, early) = advance_past_history(&[], between, 7, 8, 0);
        assert_eq!(newest, 8);
        assert_eq!(early, vec![(9, "tick 9".to_string())]);
    }

    #[test]
    fn advance_past_history_ignores_match_past_sync_barrier() {
        let between = vec![(8, "tick 8".to_string()), (11, "tick 7".to_string())];
        let (newest, early) =
            advance_past_history(&["tick 7".to_string()], between.clone(), 7, 10, 1);
        assert_eq!(newest, 7);
        assert_eq!(early, between);
    }
}
