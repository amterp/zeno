//! `muster plugin logs`: what plugins logged, read by each daemon from its own log file and
//! then, with `--follow`, from its log as it is written.
//!
//! The daemon reads the file rather than this command, because a daemon on another machine
//! keeps its log there, and because the records it holds for a follower are only its last
//! thousand, which a busy daemon writes in minutes.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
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
        match history(&target, asked) {
            Ok(lines) => {
                if lines.is_empty() && !json && !asked.follow {
                    let _ = writeln!(out, "{}", nothing_from(&target, asked.name.as_deref()));
                }
                for line in &lines {
                    let _ = writeln!(out, "{}", shown(line, &target, prefixed, json));
                }
                answered.push((target, lines));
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
    let _ = out.flush();
    follow(answered, asked, prefixed, json, out, errors)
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

/// Follows each daemon's log on a thread of its own, printing each new record about the plugin,
/// until interrupted or every daemon has hung up.
fn follow(
    answered: Vec<(Target, Vec<String>)>,
    asked: &PluginLogs,
    prefixed: bool,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let (heard, hearing) = mpsc::channel();
    for (target, printed) in answered {
        let (heard, asked) = (heard.clone(), asked.clone());
        std::thread::spawn(move || {
            let printed: HashSet<String> = printed.into_iter().collect();
            let ended = follow_one(&target, &asked, &printed, |line| {
                heard.send(Heard::Line(shown(&line, &target, prefixed, json))).is_ok()
            });
            let why = match ended {
                Ok(()) => "hung up".to_string(),
                Err(trouble) => trouble.detail().to_string(),
            };
            let _ = heard.send(Heard::Gone(format!(
                "muster: stopped following the log of {}: {why}",
                target.machine
            )));
        });
    }
    drop(heard);
    while let Ok(heard) = hearing.recv() {
        match heard {
            Heard::Line(line) => {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
            Heard::Gone(said) => {
                let _ = writeln!(errors, "{said}");
            }
        }
    }
    1
}

/// Follows the log of the daemon at `target`, handing `print` each record about the plugin
/// written after the history already printed, until the daemon hangs up or `print` says stop.
///
/// The daemon first replays the records it holds, up to the newest it has written, which the
/// history read from its files already covers. A record written after that and before the files
/// were read is in the history too, and is known by its text, which carries its time to the
/// nanosecond.
fn follow_one(
    target: &Target,
    asked: &PluginLogs,
    printed: &HashSet<String>,
    mut print: impl FnMut(String) -> bool,
) -> Result<(), Trouble> {
    use daemon_proto::control_message::Message;
    use daemon_proto::session_request::{FollowLog, Request};
    let (mut stream, _) = daemon::connect_welcomed(&target.socket, ConnectionKind::Control)?;
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(Request::FollowLog(FollowLog { after: None })),
    });
    connection::send(&mut stream, &daemon_proto::Request { id: 1, service: Some(service) })
        .map_err(|error| Trouble::Unreachable(format!("{}: {error}", target.socket.display())))?;
    let mut replayed_through = None;
    let mut waiting: Vec<(u64, String)> = Vec::new();
    loop {
        let message = match connection::receive::<daemon_proto::ControlMessage>(&mut stream) {
            Ok(Some(daemon_proto::ControlMessage { message: Some(message) })) => message,
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => return Ok(()),
        };
        let line = match message {
            Message::Answer(answer) => {
                let Some(daemon_proto::answer::Detail::Followed(followed)) = answer.detail else {
                    return Err(Trouble::Refused(answer.reason));
                };
                replayed_through = Some(followed.newest);
                for (number, line) in std::mem::take(&mut waiting) {
                    if number > followed.newest && !wanted(&line, asked, printed, &mut print) {
                        return Ok(());
                    }
                }
                continue;
            }
            Message::LogLine(line) => line,
            _ => continue,
        };
        match replayed_through {
            // Until the answer says where the replay ends, a record cannot be told from it.
            None => waiting.push((line.number, line.line)),
            Some(newest) if line.number <= newest => {}
            Some(_) => {
                if !wanted(&line.line, asked, printed, &mut print) {
                    return Ok(());
                }
            }
        }
    }
}

/// Hands `print` the record when it is about the plugin and was not printed already; false when
/// `print` says stop.
fn wanted(
    line: &str,
    asked: &PluginLogs,
    printed: &HashSet<String>,
    print: &mut impl FnMut(String) -> bool,
) -> bool {
    if printed.contains(line) || !about(line, asked) {
        return true;
    }
    print(line.to_string())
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

/// One record as printed: its JSON with the machine and the daemon's socket added, as
/// `muster plugin list --json` names them, or a line of text.
fn shown(line: &str, target: &Target, prefixed: bool, json: bool) -> String {
    let Ok(Value::Object(mut record)) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    if json {
        record.insert("machine".to_string(), Value::from(target.machine.clone()));
        record.insert("daemon".to_string(), Value::from(target.socket.display().to_string()));
        return Value::Object(record).to_string();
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
}
