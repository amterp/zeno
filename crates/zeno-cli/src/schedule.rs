//! `zeno schedule`: commands a daemon runs later, asked of the daemon itself.
//!
//! A schedule lives on one daemon, which keeps it on disk and runs its command, so every verb
//! here is one request to a daemon's socket and needs no window. A window is asked only to say
//! which daemon holds a pane, or which socket a daemon's id names.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use zeno_core::pane_address::{self, Address};
use zeno_core::schedule::format_local;
use zeno_daemon_proto::{
    self as daemon_proto, ConnectionKind, Outcome, schedule, schedule_request,
};

use crate::args::ScheduleTask;
use crate::daemon::MayStart;
use crate::plugins::{Target, WINDOW_PATIENCE, resolve_daemon};
use crate::{Trouble, daemon, dial, environment, windowless};

/// What the command line and the process said beside the verb.
pub(crate) struct Asked<'a> {
    pub socket: Option<&'a str>,
    pub no_window: bool,
    pub environment: &'a BTreeMap<String, String>,
    pub here: Option<&'a Path>,
    pub json: bool,
}

/// A schedule and the daemon that keeps it.
struct Kept {
    machine: String,
    schedule: daemon_proto::Schedule,
}

/// A daemon to ask.
struct Daemon {
    target: Target,
    /// What `--daemon` calls it.
    id: String,
    /// Whether it runs on the machine this does, where this directory and this window's socket
    /// mean what they mean here.
    near: bool,
}

/// The machine a pane this runs in is on, when a window reaches it over SSH. From there only
/// that machine's own daemon can be dialed: the sockets a window lists are paths on the
/// machine the window is on.
struct Far {
    daemon_id: String,
    host: String,
}

pub(crate) fn run(
    task: &ScheduleTask,
    asked: &Asked,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let done = match task {
        ScheduleTask::Add { .. } => add(task, asked, errors),
        ScheduleTask::List { pane, daemon } => list(pane.as_deref(), daemon.as_deref(), asked),
        ScheduleTask::Show { id, daemon } => {
            holder(id, daemon.as_deref(), asked).map(|(_, kept)| shown(&kept, asked.json))
        }
        ScheduleTask::Cancel { id, daemon } => holder(id, daemon.as_deref(), asked)
            .and_then(|(daemon, _)| {
                let cancel =
                    schedule_request::Ask::Cancel(schedule_request::Cancel { id: id.clone() });
                ask(&daemon.target, cancel, None)
            })
            .map(
                |_| if asked.json { json!({ "cancelled": id }).to_string() } else { String::new() },
            ),
        ScheduleTask::Run { id, daemon } => {
            holder(id, daemon.as_deref(), asked).and_then(|(daemon, _)| {
                let run = schedule_request::Ask::Run(schedule_request::Run { id: id.clone() });
                let started = one(ask(&daemon.target, run, None)?, &daemon.target)?;
                Ok(if asked.json { as_json(&started).to_string() } else { String::new() })
            })
        }
    };
    match done {
        Ok(text) => {
            if !text.is_empty() {
                let _ = writeln!(out, "{}", text.trim_end());
            }
            0
        }
        Err(trouble) => crate::report(&trouble, asked.json, errors),
    }
}

fn add(task: &ScheduleTask, asked: &Asked, errors: &mut impl Write) -> Result<String, Trouble> {
    let ScheduleTask::Add { in_ms, at, cron, catch_up_ms, id, replace, daemon, cwd, pane, command } =
        task
    else {
        unreachable!("called for add alone")
    };
    let when = match (in_ms, at, cron) {
        (Some(in_ms), _, _) => schedule_request::add::When::InMs(*in_ms),
        (_, Some(at), _) => schedule_request::add::When::At(at.clone()),
        (_, _, Some(cron)) => schedule_request::add::When::Cron(cron.clone()),
        (None, None, None) => unreachable!("clap requires one of them"),
    };
    let (daemon, pane) = match (pane, daemon) {
        (Some(typed), _) => {
            let (daemon, pane) = holder_of_pane(typed, asked)?;
            (daemon, Some(pane))
        }
        (None, Some(named)) => (daemon_named(named, asked)?, None),
        (None, None) => (here(asked)?, None),
    };
    // A daemon on another machine is told no directory of this one, and runs the command in
    // its own home unless `--cwd` names a directory there.
    let cwd = match (cwd, asked.here) {
        (Some(cwd), Some(here)) if daemon.near => Some(here.join(cwd)),
        (Some(cwd), _) => Some(cwd.clone()),
        (None, here) if daemon.near => here.map(Path::to_path_buf),
        (None, _) => None,
    };
    let window_socket = match asked.socket {
        Some(named) => std::path::absolute(named).ok().map(|at| at.to_string_lossy().into_owned()),
        None => asked.environment.get(environment::WINDOW_SOCKET).cloned(),
    }
    .filter(|socket| daemon.near && !socket.is_empty());
    let add = schedule_request::Ask::Add(schedule_request::Add {
        when: Some(when),
        catch_up_ms: *catch_up_ms,
        id: id.clone(),
        replace: *replace,
        argv: command.clone(),
        cwd: cwd.map(|cwd| cwd.to_string_lossy().into_owned()),
        pane,
        window_socket,
    });
    // Only this machine's daemon is this command's to start.
    let may_start =
        daemon.near.then_some(MayStart { environment: asked.environment, json: asked.json });
    let added = one(ask(&daemon.target, add, may_start)?, &daemon.target)?;
    if asked.json {
        return Ok(as_json(&added).to_string());
    }
    if let Some(next_due_at_ms) = added.schedule.next_due_at_ms {
        let due = format_local(next_due_at_ms, added.schedule.utc_offset_s);
        crate::say_note(&format!("{} runs at {due}", added.schedule.id), false, errors);
    }
    Ok(added.schedule.id)
}

fn list(pane: Option<&str>, daemon: Option<&str>, asked: &Asked) -> Result<String, Trouble> {
    let list = |pane: Option<String>| schedule_request::Ask::List(schedule_request::List { pane });
    let mut kept = Vec::new();
    if let Some(typed) = pane {
        let (daemon, pane) = holder_of_pane(typed, asked)?;
        kept.extend(ask(&daemon.target, list(Some(pane)), None)?);
    } else if let Some(named) = daemon {
        kept.extend(ask(&daemon_named(named, asked)?.target, list(None), None)?);
    } else {
        let daemons = daemons(asked)?;
        let alone = daemons.len() == 1;
        for Daemon { target, .. } in daemons {
            match ask(&target, list(None), None) {
                Ok(schedules) => kept.extend(schedules),
                // One machine out of reach must not hide what the others keep.
                Err(trouble) if !alone => kept.push(Kept {
                    machine: target.machine,
                    schedule: daemon_proto::Schedule {
                        id: format!("({})", trouble.detail()),
                        ..Default::default()
                    },
                }),
                Err(trouble) => return Err(trouble),
            }
        }
    }
    if asked.json {
        let rows: Vec<Value> =
            kept.iter().filter(|kept| kept.schedule.created_at_ms != 0).map(as_json).collect();
        return Ok(json!({ "schedules": rows }).to_string());
    }
    Ok(table(&kept))
}

/// The one daemon keeping the schedule called `id`, with the schedule as it stands.
fn holder(id: &str, daemon: Option<&str>, asked: &Asked) -> Result<(Daemon, Kept), Trouble> {
    let show = || schedule_request::Ask::Show(schedule_request::Show { id: id.to_string() });
    if let Some(named) = daemon {
        let daemon = daemon_named(named, asked)?;
        let kept = one(ask(&daemon.target, show(), None)?, &daemon.target)?;
        return Ok((daemon, kept));
    }
    let mut found = Vec::new();
    let mut missed = None;
    for daemon in daemons(asked)? {
        match asked_of(&daemon.target, show(), None) {
            Ok(Found::Schedules(schedules)) => {
                let kept = one(schedules, &daemon.target)?;
                found.push((daemon, kept));
            }
            Ok(Found::NotThere(_)) => {}
            Err(trouble) => missed = Some(trouble),
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(missed.unwrap_or_else(|| {
            Trouble::Refused(format!(
                "no schedule is called {id}. `zeno schedule list` shows every one."
            ))
        })),
        _ => Err(Trouble::Refused(format!(
            "several daemons keep a schedule called {id}: {}. Say which with --daemon.",
            found.iter().map(|(daemon, _)| daemon.id.as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

/// This pane's daemon, or this machine's outside any pane.
fn here(asked: &Asked) -> Result<Daemon, Trouble> {
    let target = resolve_daemon(None, asked.socket, asked.no_window, asked.environment)?;
    Ok(Daemon { target, id: "local".to_string(), near: true })
}

/// The daemon `--daemon` names, by the id `zeno window` gives it.
fn daemon_named(named: &str, asked: &Asked) -> Result<Daemon, Trouble> {
    if let Some((_, Some(far))) = seen(asked)? {
        return if named == far.daemon_id {
            own(&far, asked)
        } else {
            Err(out_of_reach(named, &far))
        };
    }
    let target = resolve_daemon(Some(named), asked.socket, asked.no_window, asked.environment)?;
    let near = target.machine == THIS_MACHINE;
    Ok(Daemon { target, id: named.to_string(), near })
}

/// Every daemon that can be asked from here: the ones the window is attached to, or this pane's
/// or this machine's alone when no window says or this runs on a machine the window reaches
/// over SSH.
fn daemons(asked: &Asked) -> Result<Vec<Daemon>, Trouble> {
    match seen(asked)? {
        Some((_, Some(far))) => return Ok(vec![own(&far, asked)?]),
        Some((window, None)) => {
            let daemons: Vec<Daemon> = window
                .daemons
                .iter()
                .filter(|machine| !machine.socket.is_empty())
                .map(daemon_at)
                .collect();
            if !daemons.is_empty() {
                return Ok(daemons);
            }
        }
        None => {}
    }
    here(asked).map(|daemon| vec![daemon])
}

/// What the window is showing, and the machine this runs on when that is not the window's. An
/// error for a window named with `--socket` that does not say.
fn seen(asked: &Asked) -> Result<Option<(zeno_proto::Window, Option<Far>)>, Trouble> {
    use zeno_proto::response::Payload;
    if asked.no_window {
        return Ok(None);
    }
    let read = crate::read_window();
    let answer = dial::ask_within(&read, asked.socket, asked.environment, WINDOW_PATIENCE);
    let window = match answer {
        Ok(zeno_proto::Response { payload: Some(Payload::Window(window)) }) => window,
        Err(trouble) if asked.socket.is_some() || matches!(trouble, Trouble::Refused(_)) => {
            return Err(trouble);
        }
        _ => return Ok(None),
    };
    let far = asked.environment.get(environment::PANE_NAME).and_then(|own| {
        let held = dial::panes_held(&window);
        let pane = held.iter().find(|candidate| candidate.pane == own)?;
        let machine = window.daemons.iter().find(|machine| machine.daemon_id == pane.machine)?;
        (!machine.host.is_empty())
            .then(|| Far { daemon_id: machine.daemon_id.clone(), host: machine.host.clone() })
    });
    Ok(Some((window, far)))
}

const THIS_MACHINE: &str = "this machine";

fn daemon_at(machine: &zeno_proto::Machine) -> Daemon {
    let near = machine.host.is_empty();
    Daemon {
        target: Target::direct(
            if near { THIS_MACHINE.to_string() } else { machine.host.clone() },
            machine.socket.clone().into(),
        ),
        id: machine.daemon_id.clone(),
        near,
    }
}

/// The daemon of the machine this runs on, which the window calls by another name.
fn own(far: &Far, asked: &Asked) -> Result<Daemon, Trouble> {
    Ok(Daemon {
        target: Target::direct(far.host.clone(), daemon::socket_or_refusal(asked.environment)?),
        id: far.daemon_id.clone(),
        near: true,
    })
}

fn out_of_reach(daemon_id: &str, far: &Far) -> Trouble {
    Trouble::Refused(format!(
        "daemon {daemon_id} cannot be asked from {}: a pane there reaches that machine's own \
         daemon, {}, alone. Run this in a pane on the machine {daemon_id} is on.",
        far.host, far.daemon_id
    ))
}

/// The daemon that owns the pane somebody typed, and the pane as that daemon is to be asked for
/// it. With no window to say, this machine's daemon is asked and reads the name itself.
fn holder_of_pane(typed: &str, asked: &Asked) -> Result<(Daemon, String), Trouble> {
    let Some((window, far)) = seen(asked)? else {
        return Ok((here(asked)?, typed.to_string()));
    };
    let candidates = dial::panes_held(&window);
    let id = match pane_address::resolve(typed, &candidates) {
        Address::Pane(id) => id,
        Address::AsTyped => typed.to_string(),
        Address::Ambiguous(why) | Address::Renamed(why) => return Err(Trouble::Refused(why)),
    };
    let owner = candidates
        .iter()
        .find(|candidate| candidate.pane == id)
        .and_then(|pane| window.daemons.iter().find(|machine| machine.daemon_id == pane.machine));
    match (owner, far) {
        (Some(machine), Some(far)) if machine.daemon_id != far.daemon_id => {
            Err(out_of_reach(&machine.daemon_id, &far))
        }
        (_, Some(far)) => Ok((own(&far, asked)?, id)),
        (Some(machine), None) if !machine.socket.is_empty() => Ok((daemon_at(machine), id)),
        _ => Ok((here(asked)?, typed.to_string())),
    }
}

/// What a daemon answered: its schedules, or that it keeps none by the id asked for.
enum Found {
    Schedules(Vec<Kept>),
    NotThere(String),
}

fn ask(
    target: &Target,
    ask: schedule_request::Ask,
    may_start: Option<MayStart>,
) -> Result<Vec<Kept>, Trouble> {
    match asked_of(target, ask, may_start)? {
        Found::Schedules(kept) => Ok(kept),
        Found::NotThere(reason) => Err(Trouble::Refused(reason)),
    }
}

fn asked_of(
    target: &Target,
    ask: schedule_request::Ask,
    may_start: Option<MayStart>,
) -> Result<Found, Trouble> {
    let kind = ConnectionKind::Control;
    let (stream, welcome) = match may_start {
        Some(may) => daemon::connect_or_start(&target.socket, kind, may)?,
        None => daemon::connect_welcomed(&target.socket, kind)?,
    };
    let named = format!("the zeno-daemon on {}", target.machine);
    if let Some(refused) = daemon_proto::version::too_old(
        &named,
        welcome.protocol.as_ref(),
        daemon_proto::version::SCHEDULES,
        "keep schedules",
        "asked",
    ) {
        return Err(Trouble::Refused(refused));
    }
    let request = daemon_proto::session_request::Request::Schedule(daemon_proto::ScheduleRequest {
        ask: Some(ask),
    });
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(request),
    });
    let answer = windowless::answered(stream, &target.socket, service)?;
    match answer.outcome() {
        Outcome::Done | Outcome::AlreadySo => {}
        Outcome::NotThere => return Ok(Found::NotThere(answer.reason)),
        _ => return Err(Trouble::Refused(answer.reason)),
    }
    match answer.detail {
        Some(daemon_proto::answer::Detail::Schedules(schedules)) => Ok(Found::Schedules(
            schedules
                .schedules
                .into_iter()
                .map(|schedule| Kept { machine: target.machine.clone(), schedule })
                .collect(),
        )),
        _ => Err(Trouble::Unanswered(format!("{named} sent no schedules in its answer"))),
    }
}

fn one(mut kept: Vec<Kept>, target: &Target) -> Result<Kept, Trouble> {
    if kept.len() == 1 {
        return Ok(kept.remove(0));
    }
    Err(Trouble::Unanswered(format!(
        "the zeno-daemon on {} answered with {} schedules where one was asked for",
        target.machine,
        kept.len()
    )))
}

fn state_name(schedule: &daemon_proto::Schedule) -> &'static str {
    match schedule.state() {
        schedule::State::Pending => "pending",
        schedule::State::Done => "done",
        schedule::State::Failed => "failed",
        schedule::State::Missed => "missed",
        schedule::State::Unspecified => "unknown",
    }
}

fn trigger_name(trigger: schedule::Trigger) -> &'static str {
    match trigger {
        schedule::Trigger::Due => "due",
        schedule::Trigger::CatchUp => "catch_up",
        schedule::Trigger::Manual => "manual",
        schedule::Trigger::Unspecified => "unknown",
    }
}

fn as_json(kept: &Kept) -> Value {
    let schedule = &kept.schedule;
    let when = match &schedule.when {
        Some(schedule::When::OnceAtMs(at_ms)) => json!({ "once_at_ms": at_ms }),
        Some(schedule::When::Cron(cron)) => json!({ "cron": cron }),
        None => Value::Null,
    };
    json!({
        "id": schedule.id,
        "source": source_name(schedule),
        "source_install": schedule.source_install,
        "machine": kept.machine,
        "state": state_name(schedule),
        "when": when,
        "next_due_at_ms": schedule.next_due_at_ms,
        "catch_up_ms": schedule.catch_up_ms,
        "argv": schedule.argv,
        "cwd": schedule.cwd,
        "pane": schedule.pane,
        "running": schedule.running.as_ref().map(|running| json!({
            "started_at_ms": running.started_at_ms,
            "trigger": trigger_name(running.trigger()),
        })),
        "last_run": schedule.last_run.as_ref().map(|ran| json!({
            "ran_at_ms": ran.ran_at_ms,
            "finished_at_ms": ran.finished_at_ms,
            "exit_code": ran.exit_code,
            "signal": ran.signal,
            "failure": ran.failure,
            "stderr_tail": ran.stderr_tail,
            "trigger": trigger_name(ran.trigger()),
        })),
        "last_missed_at_ms": schedule.last_missed_at_ms,
        "missed_count": schedule.missed_count,
        "skipped_running_count": schedule.skipped_running_count,
        "consecutive_failures": schedule.consecutive_failures,
        "created_at_ms": schedule.created_at_ms,
        "utc_offset_s": schedule.utc_offset_s,
    })
}

fn source_name(schedule: &daemon_proto::Schedule) -> &'static str {
    match schedule.source() {
        schedule::Source::Runtime => "runtime",
        schedule::Source::Config => "config",
    }
}

/// A command as somebody could type it again: a word a shell would split or expand is quoted.
fn command_line(argv: &[String]) -> String {
    let plain = |word: &str| {
        !word.is_empty()
            && word
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    };
    argv.iter()
        .map(
            |word| {
                if plain(word) {
                    word.clone()
                } else {
                    format!("'{}'", word.replace('\'', r"'\''"))
                }
            },
        )
        .collect::<Vec<_>>()
        .join(" ")
}

fn outcome(ran: &schedule::Ran) -> String {
    match (&ran.failure, ran.signal, ran.exit_code) {
        (Some(failure), _, _) => failure.clone(),
        (None, Some(signal), _) => format!("killed by signal {signal}"),
        (None, None, Some(exit_code)) => format!("exit {exit_code}"),
        (None, None, None) => "ended without saying how".to_string(),
    }
}

/// When a schedule runs next, or how it stands when it will not run again.
fn standing(schedule: &daemon_proto::Schedule) -> String {
    if schedule.running.is_some() {
        return "running".to_string();
    }
    match (schedule.next_due_at_ms, &schedule.last_run) {
        (Some(next_due_at_ms), _) => {
            let due = format_local(next_due_at_ms, schedule.utc_offset_s);
            // Without the seconds and the zone, which `show` gives.
            due.get(..16).unwrap_or(&due).to_string()
        }
        (None, Some(ran)) if schedule.state() == schedule::State::Failed => {
            format!("failed ({})", outcome(ran))
        }
        (None, _) => state_name(schedule).to_string(),
    }
}

fn table(kept: &[Kept]) -> String {
    let several = kept.iter().any(|row| row.machine != kept[0].machine);
    let mut counts = BTreeMap::new();
    for row in kept {
        *counts.entry((&row.machine, &row.schedule.id)).or_insert(0) += 1;
    }
    let rows: Vec<[String; 5]> = kept
        .iter()
        .map(|row| {
            let schedule = &row.schedule;
            if schedule.created_at_ms == 0 {
                return [
                    row.machine.clone(),
                    schedule.id.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                ];
            }
            let when = match &schedule.when {
                Some(schedule::When::Cron(cron)) => format!("cron {cron}"),
                _ => "once".to_string(),
            };
            let mut command = command_line(&schedule.argv);
            if let Some(pane) = &schedule.pane {
                command = format!("[{pane}] {command}");
            }
            let duplicate = counts[&(&row.machine, &schedule.id)] > 1;
            let id = if duplicate && let Some(source) = &schedule.source_install {
                format!("{} ({source})", schedule.id)
            } else {
                schedule.id.clone()
            };
            let id = if several { format!("{}  {id}", row.machine) } else { id };
            [id, standing(schedule), when, source_name(schedule).to_string(), command]
        })
        .collect();
    let width =
        |column: usize| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2), width(3)];
    rows.iter()
        .map(|row| {
            format!(
                "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {}",
                row[0],
                row[1],
                row[2],
                row[3],
                row[4],
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2],
                w3 = widths[3],
            )
            .trim_end()
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn shown(kept: &Kept, json: bool) -> String {
    if json {
        return as_json(kept).to_string();
    }
    let schedule = &kept.schedule;
    let at = |at_ms: u64| format_local(at_ms, schedule.utc_offset_s);
    let mut lines = vec![
        format!("id: {}", schedule.id),
        format!("source: {}", source_name(schedule)),
        format!(
            "state: {}",
            if schedule.running.is_some() { "running" } else { state_name(schedule) }
        ),
    ];
    if let Some(source) = &schedule.source_install {
        lines.push(format!("source install: {source}"));
    }
    match &schedule.when {
        Some(schedule::When::Cron(cron)) => lines.push(format!("when: cron {cron}")),
        Some(schedule::When::OnceAtMs(at_ms)) => lines.push(format!("when: once, {}", at(*at_ms))),
        None => {}
    }
    if let Some(next_due_at_ms) = schedule.next_due_at_ms {
        lines.push(format!("next: {}", at(next_due_at_ms)));
    }
    lines.push(format!("catch-up: {}", length(schedule.catch_up_ms)));
    lines.push(format!("command: {}", command_line(&schedule.argv)));
    lines.push(format!("cwd: {}", schedule.cwd));
    if let Some(pane) = &schedule.pane {
        lines.push(format!("pane: {pane}"));
    }
    lines.push(format!("daemon: {}", kept.machine));
    if let Some(running) = &schedule.running {
        lines.push(format!("running since: {}", at(running.started_at_ms)));
    }
    if let Some(ran) = &schedule.last_run {
        lines.push(format!(
            "last run: {}, {}, took {}",
            at(ran.ran_at_ms),
            outcome(ran),
            length(ran.finished_at_ms.saturating_sub(ran.ran_at_ms))
        ));
        if !ran.stderr_tail.is_empty() {
            lines.push("stderr:".to_string());
            lines.extend(ran.stderr_tail.trim_end().lines().map(|line| format!("  {line}")));
        }
    }
    if schedule.consecutive_failures > 1 {
        lines.push(format!("failed runs in a row: {}", schedule.consecutive_failures));
    }
    if let Some(last_missed_at_ms) = schedule.last_missed_at_ms {
        lines.push(format!(
            "missed: {}, last a run due {}",
            schedule.missed_count.max(1),
            at(last_missed_at_ms)
        ));
    }
    if schedule.skipped_running_count > 0 {
        lines
            .push(format!("skipped while still running: {} times", schedule.skipped_running_count));
    }
    lines.join("\n")
}

/// A length of time in the largest unit that says it exactly, as `--in` reads one.
fn length(ms: u64) -> String {
    match ms {
        0 => "0s".to_string(),
        ms if ms % 3_600_000 == 0 => format!("{}h", ms / 3_600_000),
        ms if ms % 60_000 == 0 => format!("{}m", ms / 60_000),
        ms if ms % 1000 == 0 => format!("{}s", ms / 1000),
        ms => format!("{ms}ms"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(schedule: daemon_proto::Schedule) -> Kept {
        Kept { machine: "this machine".to_string(), schedule }
    }

    #[test]
    fn a_command_is_shown_as_it_could_be_typed_again() {
        let argv = ["zeno", "msg", "post", "--to", "otter", "it's time", ""].map(String::from);
        assert_eq!(command_line(&argv), r"zeno msg post --to otter 'it'\''s time' ''");
    }

    #[test]
    fn a_length_is_written_in_the_unit_that_says_it_exactly() {
        assert_eq!(
            [0, 1500, 90_000, 1_200_000, 7_200_000].map(length),
            ["0s", "1500ms", "90s", "20m", "2h"]
        );
    }

    #[test]
    fn a_list_says_when_each_runs_next_or_how_it_ended() {
        let pending = daemon_proto::Schedule {
            id: "nightly".to_string(),
            when: Some(schedule::When::Cron("0 3 * * *".to_string())),
            argv: vec!["make".to_string(), "clean".to_string()],
            next_due_at_ms: Some(1_796_871_600_000),
            state: schedule::State::Pending.into(),
            created_at_ms: 1,
            utc_offset_s: 3600,
            ..Default::default()
        };
        let failed = daemon_proto::Schedule {
            id: "s_k3f9a2".to_string(),
            when: Some(schedule::When::OnceAtMs(5)),
            argv: vec!["false".to_string()],
            pane: Some("p1".to_string()),
            state: schedule::State::Failed.into(),
            last_run: Some(schedule::Ran { exit_code: Some(1), ..Default::default() }),
            created_at_ms: 1,
            ..Default::default()
        };
        assert_eq!(
            table(&[kept(pending), kept(failed)]),
            "nightly   2026-12-10 04:00  cron 0 3 * * *  runtime  make clean\n\
             s_k3f9a2  failed (exit 1)   once            runtime  [p1] false"
        );
    }

    #[test]
    fn show_gives_the_last_run_and_what_it_wrote() {
        let schedule = daemon_proto::Schedule {
            id: "nightly".to_string(),
            when: Some(schedule::When::Cron("0 3 * * *".to_string())),
            argv: vec!["make".to_string()],
            cwd: "/work".to_string(),
            catch_up_ms: 3_600_000,
            next_due_at_ms: Some(1_796_871_600_000),
            state: schedule::State::Pending.into(),
            last_run: Some(schedule::Ran {
                ran_at_ms: 1_796_785_200_000,
                finished_at_ms: 1_796_785_202_000,
                exit_code: Some(2),
                stderr_tail: "make: no rule\n".to_string(),
                ..Default::default()
            }),
            consecutive_failures: 2,
            created_at_ms: 1,
            ..Default::default()
        };
        assert_eq!(
            shown(&kept(schedule), false),
            "id: nightly\n\
             source: runtime\n\
             state: pending\n\
             when: cron 0 3 * * *\n\
             next: 2026-12-10 03:00:00 +00:00\n\
             catch-up: 1h\n\
             command: make\n\
             cwd: /work\n\
             daemon: this machine\n\
             last run: 2026-12-09 03:00:00 +00:00, exit 2, took 2s\n\
             stderr:\n  make: no rule\n\
             failed runs in a row: 2"
        );
    }
}
