//! Replacing a running daemon without ending a pane (MIP-3 section 10, Fencil:
//! daemon-live-handoff).
//!
//! The daemon being replaced starts its successor with one end of a socket pair and hands it,
//! in order, the socket, the session, the terminals and the panes that run no program. Each
//! terminal sends its PTY master, its record and a replay. Any other pane sends its record, and
//! the successor reads a canvas's document from disk and starts a type's code once it serves.
//! Until the successor says it serves, the old daemon keeps every
//! descriptor and holds its accept loop, its persister and the terminal readers.
//!
//! Connections are not carried over. Each one ends when the old daemon exits, and its client
//! connects again to the same socket, where the new daemon serves.

mod fds;

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use prost::Message as _;
use serde::{Deserialize, Serialize};

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::telemetry::event::{ErrorCode, Subsystem};
use zeno_daemon_proto::version::{
    CANVASES, CONVERSATION_PANES, FLOATING_PANES, PANE_TYPES, PLUGINS, PROGRAM_RESUME, PROTOCOL,
    TRAILING_LOGS, compatible,
};
use zeno_daemon_proto::{self as proto, connection, handoff};
use zeno_lua::host::{PluginId, PluginIdentity};

use crate::clock;
use crate::daemon_log::DaemonLog;
use crate::data::Data;
use crate::effects::Reported;
use crate::machine_links::MachineLinks;
use crate::messages::{Block, BlockNotice, SavedDoorbell};
use crate::pane::{ParkedWriter, PromptInput, Turns, TypedBy};
use crate::persist::{self, Persister};
use crate::pty::Grid;
use crate::server::Socket;
use crate::session::{
    HANDING_OVER, HandedPane, Handing, Places, Programless, Replacement, Reply, Resuming, Saved,
    SavedResumeLeft, Shared, Stop, saved_document,
};
use zeno_descriptors::Sealing;

/// How long either side waits for the other at one step before giving the handoff up.
const STEP: Duration = Duration::from_secs(10);

/// How long the successor has to answer `--version`, which it is run with once before any pane
/// is touched. macOS checks a binary the first time it runs: inside a step of the handoff that
/// would outlast [`STEP`], and here it costs only the wait. The app's own launch waits the same,
/// since an update's first start of a new daemon is either one.
const LAUNCH: Duration = zeno_daemon_proto::launch::LAUNCH_PATIENCE;

/// A replay goes in pieces of this, each well inside the largest frame.
const PIECE: usize = 1 << 20;

/// The waiting input of the panes' types goes in messages of about this.
const KEYS_PIECE: usize = 4 << 20;

/// The most that a message of waiting input may be: one event that came in the largest message a
/// client can send, and what says whose it is.
const LARGEST_KEYS: u32 = connection::LARGEST_MESSAGE + (1 << 10);

/// How long the clients have to end their input connections once they are told to. One over ssh
/// hears it half a round trip later.
const INPUT_ENDS: Duration = Duration::from_millis(500);

/// The descriptor the successor finds its end of the socket pair on.
const LINK: RawFd = 3;

/// How long the old daemon waits for what it told its subscribers and bridges to be written
/// before exiting.
const FLUSH: Duration = Duration::from_secs(1);

/// Test-only faults, a comma-separated list read by both daemons, each acting on its own: the
/// daemon taking over `refuse`, `exit-before-ready`, `exit-after-commit`, `pause-after-accept`,
/// `pause-before-ready` and `pause-before-serving`, and the daemon handing over
/// `pause-before-freeze`, `pause-plugins-frozen`, `pause-before-hold`, `pause-after-serving`,
/// `pause-handing-keys`, `pause-before-refusal`, `legacy-session-state` to omit live JSON fields, and
/// `report-before-settle`, which queues a report just before it waits for the reports, as a reader
/// does that reports as it parks, `restart-before-settle`, which queues a restart of each shell's
/// type there, as Return does in a broken one, `short-launch`, which gives the successor one second
/// rather than [`LAUNCH`] to answer `--version`, and `slow-detach`, which makes a stream's writer
/// wait before writing a bridge's detach, as a loaded machine can.
const FAULT: &str = "ZENO_DAEMON_HANDOFF_FAULT";

/// The faults this daemon was started with. Read only by a debug build, which is what every test
/// runs: a shipped daemon never reads the variable, so nothing in a user's environment can make
/// one fail a handoff.
#[derive(Debug, Default)]
pub(crate) struct Faults(Vec<String>);

impl Faults {
    pub(crate) fn read() -> Faults {
        if cfg!(debug_assertions) {
            let faults = std::env::var(FAULT).unwrap_or_default();
            Faults(faults.split(',').filter(|f| !f.is_empty()).map(str::to_string).collect())
        } else {
            Faults::default()
        }
    }

    pub(crate) fn has(&self, fault: &str) -> bool {
        self.0.iter().any(|named| named == fault)
    }

    /// With `pause-<step>`, writes this daemon's pid to `<socket>.handoff-paused` and waits
    /// until a test removes it, so the test can land a signal or a kill at exactly this step.
    fn pause(&self, step: &str, socket: &Path) {
        if !self.has(&format!("pause-{step}")) {
            return;
        }
        let mut marker = socket.as_os_str().to_owned();
        marker.push(".handoff-paused");
        let marker = std::path::PathBuf::from(marker);
        if std::fs::write(&marker, std::process::id().to_string()).is_err() {
            return;
        }
        let deadline = clock::machine_now() + Duration::from_mins(1);
        while marker.exists() && clock::machine_now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn send(link: &mut UnixStream, message: handoff::Message) -> Result<(), String> {
    let most = match message {
        handoff::Message::TypeKeys(_) => LARGEST_KEYS,
        _ => connection::LARGEST_MESSAGE,
    };
    connection::send_within(link, &proto::Handoff { message: Some(message) }, most)
        .map_err(|error| format!("could not send to the other daemon: {error}"))
}

fn receive(link: &mut UnixStream, awaited: &str) -> Result<handoff::Message, String> {
    match connection::receive_within::<proto::Handoff>(link, LARGEST_KEYS) {
        Ok(Some(proto::Handoff { message: Some(message) })) => Ok(message),
        Ok(Some(_)) => Err(format!("an empty message came instead of {awaited}")),
        Ok(None) => Err(format!("the other daemon hung up before {awaited}")),
        Err(error) => Err(format!("nothing readable came as {awaited}: {error}")),
    }
}

fn unexpected(awaited: &str, came: &handoff::Message) -> String {
    let came = match came {
        handoff::Message::Refused(refused) => return format!("it refused: {}", refused.reason),
        handoff::Message::Offer(_) => "an offer",
        handoff::Message::Accept(_) => "an accept",
        handoff::Message::Session(_) => "the session",
        handoff::Message::Pane(_) => "a pane",
        handoff::Message::ReplayPiece(_) => "a piece of replay",
        handoff::Message::Ready(_) => "ready",
        handoff::Message::Commit(_) => "commit",
        handoff::Message::Serving(_) => "serving",
        handoff::Message::PluginState(_) => "a plugin's state",
        handoff::Message::ForwardTable(_) => "the SSH forwards",
        handoff::Message::TrailingLogs(_) => "trailing log records",
        handoff::Message::Workspace(_) => "the workspace",
        handoff::Message::TypeKeys(_) => "the types' keys",
    };
    format!("{came} came where {awaited} belonged")
}

// ---------------------------------------------------------------------------------------------
// Handing over

pub(crate) enum Handoff {
    Done,
    Refused(Reply),
    RolledBack(Reply),
}

/// Why a handoff failed, by the daemon to look at: the new one for what came of talking to it.
enum Failure {
    ThisDaemon(String),
    NewDaemon(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::NewDaemon(why)
    }
}

/// Waits for any in-flight agent restart to finish typing its resume line before freezing the
/// session. During draining only new restarts and a second handoff are refused; unrelated panes,
/// hook reports, plugins, and SSH links continue normally.
fn drain_restarts(shared: &Arc<Shared>, replacement: &Replacement) -> Result<(), Reply> {
    if let Err(why) = shared.lock().begin_draining() {
        log::info(
            "daemon.handoff.refused",
            fields! {
                "program" => replacement.program.display(),
                "why" => why,
                "impact" => "this request changes nothing; a handoff under way, or a stop, goes \
                             on",
            },
        );
        return Err(Reply::refused(why));
    }
    let drain_limit = crate::restart::Timing::daemon().drain_limit();
    if let crate::restart::Drain::TimedOut(remaining) = shared.restarts.drain(drain_limit) {
        log::warn(
            "daemon.handoff.restart_wait_timed_out",
            fields! {
                "in_flight" => remaining,
                "waited_ms" => drain_limit.as_millis(),
                "what" => "a handoff waited for an in-flight agent restart past its time limit \
                           and is going on with the handoff anyway",
                "impact" => "an agent whose restart was still running may be left at its shell \
                             without its resume typed under the new daemon",
                "check" => "the pane's scrollback and `daemon.pane.restart_failed` in the log; \
                            resume or restart the agent by hand if it did not come back",
            },
        );
    }
    Ok(())
}

/// Hands every pane to the daemon `replacement` names. Done means it serves the socket, and
/// this daemon is to exit; anything short of that is undone, and refused with the reason.
///
/// The program is run once first, with the session unlocked and taking changes: the first run
/// of a new binary can take seconds on macOS, and nothing is refused until the panes are being
/// handed over.
pub(crate) fn hand_over(shared: &Arc<Shared>, replacement: &Replacement) -> Handoff {
    let started = clock::machine_now();
    let faults = Faults::read();
    let patience = if faults.has("short-launch") { Duration::from_secs(1) } else { LAUNCH };
    if let Err(why) = launch(&replacement.program, patience) {
        return Handoff::Refused(failed(shared, replacement, why.into()));
    }
    faults.pause("after-launch", &shared.socket.path);
    if let Err(refused) = checked_and_drained(shared, replacement) {
        return refused;
    }
    // Refused as the request would have been had it come now: nothing failed, and whatever the
    // daemon is doing instead goes on.
    if let Err(why) = shared.lock().begin_replacing() {
        log::info(
            "daemon.handoff.refused",
            fields! {
                "program" => replacement.program.display(),
                "why" => why,
                "impact" => "this request changes nothing; a handoff under way, or a stop, goes \
                             on",
            },
        );
        return Handoff::Refused(Reply::refused(why));
    }
    leave_machines(shared);
    if !shared.canvases.drain_for_handoff(STEP) {
        let why = "the daemon's canvas requests did not finish in time".to_string();
        let reply = failed(shared, replacement, Failure::ThisDaemon(why));
        resume_after_failure(shared);
        return Handoff::RolledBack(reply);
    }
    let mut handing = shared.lock().handing();
    log::info(
        "daemon.handoff.started",
        fields! {
            "program" => replacement.program.display(),
            "panes" => handing.panes.len() + handing.canvases.len() + handing.conversations.len(),
        },
    );
    let mut successor = None;
    let mut writers = Vec::new();
    match handed(shared, replacement, &mut handing, &mut successor, &mut writers) {
        Ok((accepted, mut link)) => {
            for writer in writers {
                writer.retire();
            }
            let pid = successor.as_ref().map_or(0, Child::id);
            // The new daemon has the plugins' files now; this one writes none of them again.
            shared.work.end_programs();
            shared.plugins.stop(false);
            shared.scrollback.store().retire();
            let subscribers = shared.lock().replaced(pid, accepted.daemon_version.clone());
            shared.api.end_all(zeno_api::ended::Reason::Replaced);
            faults.pause("after-serving", &shared.socket.path);
            let detaches = close_handed_panes(&handing);
            // This daemon exits once it has answered, and a bridge whose detach was still
            // queued would read a hang-up rather than REPLACED, and end rather than attach again.
            // The detach goes ahead of queued output, so it is written within this bound unless
            // the bridge has stopped reading altogether.
            let deadline = clock::machine_now() + FLUSH;
            for subscriber in subscribers {
                subscriber.flush(deadline.saturating_duration_since(clock::machine_now()));
            }
            shared.api.flush(deadline.saturating_duration_since(clock::machine_now()));
            for detach in detaches {
                detach.wait(deadline.saturating_duration_since(clock::machine_now()));
            }
            log::info(
                "daemon.handoff.done",
                fields! {
                    "successor_pid" => pid,
                    "version" => accepted.daemon_version,
                    "ms" => started.elapsed().as_millis(),
                },
            );
            let protocol = accepted.protocol.unwrap_or_default();
            finish_trailing_logs(&mut link, handing.log.as_deref(), protocol);
            send_type_keys(link, shared, protocol);
            Handoff::Done
        }
        Err(why) => {
            // The successor first, so no pane is ever read by two daemons at once.
            if let Some(mut successor) = successor {
                let _ = successor.kill();
                let _ = successor.wait();
            }
            drop(writers);
            for pane in &handing.panes {
                pane.io.release_reader();
            }
            shared.socket.accepting.release();
            // A new daemon that died after committing had pointed it at itself.
            shared.point_link();
            handing.persister.resume();
            if let Some(log) = &handing.log {
                log.write_file();
                take_in_log(log);
            }
            let reply = failed(shared, replacement, why);
            resume_after_failure(shared);
            faults.pause("before-refusal", &shared.socket.path);
            Handoff::RolledBack(reply)
        }
    }
}

/// What can be refused while the daemon still does everything, but for new agent restarts.
fn checked_and_drained(shared: &Arc<Shared>, replacement: &Replacement) -> Result<(), Handoff> {
    drain_restarts(shared, replacement).map_err(Handoff::Refused)?;
    check_types_can_go(shared, replacement).map_err(|why| {
        let log = shared.lock().log();
        if let Some(log) = log {
            take_in_log(&log);
        }
        let reply = failed(shared, replacement, why.into());
        log_resumed(shared);
        Handoff::RolledBack(reply)
    })
}

/// Writes into the log what a new daemon that failed to take over logged.
fn take_in_log(log: &DaemonLog) {
    let records = log.take_in_handed_over();
    if records > 0 {
        log::info("daemon.handoff.successor_log", fields! { "records" => records });
    }
}

/// Whether the program can hold the panes of plugins' types that are open or can be reopened, asked
/// before a copy is ended or a machine left for it.
///
/// It is started for the question alone: one that has answered waits only so long for the session,
/// and leaving a machine can wait on ssh. The handoff itself looks again at what it sends.
fn check_types_can_go(shared: &Shared, replacement: &Replacement) -> Result<(), String> {
    let state = shared.lock().persisted();
    if !state.recorded_panes().any(persist::Pane::needs_types) {
        return Ok(());
    }
    let log = shared.lock().log();
    if let Some(log) = log {
        log.forget_handed_over();
    }
    let (mut link, mut program) = start(replacement, &shared.socket.path)?;
    let accepted = offered(&mut link, 0);
    let _ = program.kill();
    let _ = program.wait();
    check_document_protocol(&state, accepted?.protocol.unwrap_or_default())
}

/// Offers `panes` panes to the daemon at the other end of `link`, and returns what it accepts.
fn offered(link: &mut UnixStream, panes: usize) -> Result<handoff::Accept, String> {
    let offer = handoff::Offer {
        protocol: Some(PROTOCOL),
        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
        pid: std::process::id(),
        panes: u32::try_from(panes).map_err(|error| error.to_string())?,
    };
    send(link, handoff::Message::Offer(offer))?;
    match receive(link, "an accept")? {
        handoff::Message::Accept(accept) => Ok(accept),
        other => Err(unexpected("an accept", &other)),
    }
}

fn close_handed_panes(handing: &Handing) -> Vec<crate::stream::Written> {
    let mut detaches = Vec::new();
    for pane in &handing.rows {
        detaches.extend(pane.screen.close(proto::DetachReason::Replaced));
    }
    for pane in &handing.panes {
        detaches.extend(pane.io.close(proto::DetachReason::Replaced));
        let dropped = pane.io.dropped_at_handoff();
        if !dropped.is_empty() {
            log::warn(
                "daemon.handoff.perform_dropped",
                fields! {
                    "pane" => pane.record.pane,
                    "dropped" => format!("{dropped:?}"),
                    "impact" => "a reset or clear_screen asked of the pane while it was \
                                 handed over was not done; its surface and terminal \
                                 agree, and still show what was there",
                    "check" => "nothing is wrong; asking again now does it",
                },
            );
        }
    }
    detaches
}

/// Done before the new daemon starts, since ending an SSH forward can wait on ssh, and the new
/// daemon waits only so long for its session.
fn leave_machines(shared: &Shared) {
    shared.copies.stop(HANDING_OVER);
    shared.work.stop();
    shared.machine_links.pause();
}

/// Hands over the keys that wait here for the panes' types, once the clients have ended their
/// input. The new daemon does none of its own before, and a retiring daemon can go on for seconds
/// after its last answer, so a client that kept its connection would be typing into nothing.
fn send_type_keys(mut link: UnixStream, shared: &Shared, protocol: proto::Version) {
    if protocol.minor < PANE_TYPES {
        return;
    }
    let any_types = shared.lock().has_views();
    if any_types {
        shared.inputs.hang_up();
        Faults::read().pause("handing-keys", &shared.socket.path);
        shared.inputs.wait_until_ended(INPUT_ENDS);
    }
    let keys = shared.lock().take_type_keys();
    send_in_pieces(&mut link, keys);
}

/// Sends input that waited here for the panes' types, or logs what is lost.
fn send_in_pieces(link: &mut UnixStream, keys: handoff::TypeKeys) {
    let events = |keys: &handoff::TypeKeys| -> usize {
        keys.panes.iter().map(|pane| pane.events.len()).sum()
    };
    let mut left = events(&keys);
    for piece in in_pieces(keys, KEYS_PIECE) {
        let of_piece = events(&piece);
        if let Err(error) = send(link, handoff::Message::TypeKeys(piece)) {
            crate::daemon_log::warn_after_seal(
                "daemon.handoff.input_lost",
                fields! {
                    "events" => left,
                    "error" => error,
                    "impact" => "keys, pastes and drops that were given to panes of plugins' types \
                                 during the handoff were not done",
                    "check" => "whether the new daemon still runs; what was typed has to be typed \
                                again",
                },
            );
            return;
        }
        left -= of_piece;
    }
}

/// `keys` as messages that hold about `most_bytes` each, or one event that is larger. There is
/// always one, and each but the last says that more follows.
fn in_pieces(keys: handoff::TypeKeys, most_bytes: usize) -> Vec<handoff::TypeKeys> {
    /// The most that a field costs beside what it holds.
    const FIELD: usize = 12;
    let mut pieces = Vec::new();
    let mut piece = handoff::TypeKeys::default();
    let mut bytes = 0;
    for handoff::type_keys::PaneKeys { pane, events } in keys.panes {
        let names_pane = pane.len() + FIELD;
        let mut of_pane = Vec::new();
        for event in events {
            let costs = event.encoded_len() + FIELD;
            if bytes > 0 && bytes + costs + names_pane > most_bytes {
                if !of_pane.is_empty() {
                    let events = std::mem::take(&mut of_pane);
                    piece.panes.push(handoff::type_keys::PaneKeys { pane: pane.clone(), events });
                }
                piece.more = true;
                pieces.push(std::mem::take(&mut piece));
                bytes = 0;
            }
            bytes += costs;
            of_pane.push(event);
        }
        if !of_pane.is_empty() {
            bytes += names_pane;
            piece.panes.push(handoff::type_keys::PaneKeys { pane, events: of_pane });
        }
    }
    pieces.push(piece);
    pieces
}

fn finish_trailing_logs(link: &mut UnixStream, log: Option<&DaemonLog>, protocol: proto::Version) {
    let Some(log) = log else { return };
    let lines = log.seal_withheld();
    if !lines.is_empty() && !send_trailing_logs(link, &lines, protocol) {
        log.append_without_rotating(&lines);
    }
}

fn log_resumed(shared: &Shared) {
    crate::daemon_log::lifecycle(
        "daemon.handoff.resumed",
        fields! { "socket" => shared.socket.path.display() },
    );
}

fn resume_after_failure(shared: &Arc<Shared>) {
    shared.lock().resume_after_failed_handoff();
    log_resumed(shared);
    shared.messages().handing_over(false);
    // Plugins only once messages and the session take changes again, or the intents they held
    // frozen would be refused as a handoff's.
    shared.plugins.resume();
    shared.schedules.thaw();
    shared.workspace.thaw();
    MachineLinks::start(shared);
    shared.work.resume();
    shared.copies.resume();
    shared.doorbell.nudge();
}

fn failed(shared: &Shared, replacement: &Replacement, failure: Failure) -> Reply {
    let (why, check) = match failure {
        Failure::ThisDaemon(why) => (
            why,
            "this daemon, which could not go on: what it logged before this line may say why. \
             Nothing is wrong with the new one, and asking again may succeed",
        ),
        Failure::NewDaemon(why) => (
            why,
            "the new daemon: what it logged, just before this line, its error on this daemon's \
             stderr, and whether the program is a zeno-daemon of the same protocol major",
        ),
    };
    shared.telemetry.failed(Subsystem::DaemonHandoff, ErrorCode::Failed);
    log::error(
        "daemon.handoff.failed",
        fields! {
            "program" => replacement.program.display(),
            "error" => why,
            "impact" => "no pane was handed over; this daemon goes on serving every pane as \
                         before",
            "check" => check,
        },
    );
    Reply::refused(format!("could not hand over to {}: {why}", replacement.program.display()))
}

fn handed(
    shared: &Shared,
    replacement: &Replacement,
    handing: &mut Handing,
    successor: &mut Option<Child>,
    writers: &mut Vec<ParkedWriter>,
) -> Result<(handoff::Accept, UnixStream), Failure> {
    let ours = |why: &str| Err(Failure::ThisDaemon(why.to_string()));
    // Two daemons writing the state file at once would share its temporary file.
    if !handing.persister.pause(STEP) {
        return ours("this daemon's write of its state file did not finish");
    }
    if !shared.socket.accepting.hold(STEP) {
        return ours("this daemon's accept loop did not stop");
    }
    if let Some(log) = &handing.log {
        log.forget_handed_over();
    }
    let (mut link, child) = start(replacement, &shared.socket.path)?;
    *successor = Some(child);
    let accepted = offered(&mut link, handing.pane_count())?;

    let protocol = accepted.protocol.unwrap_or_default();
    if !compatible(&PROTOCOL, &protocol) {
        return Err(format!(
            "this daemon speaks protocol {PROTOCOL}, and the successor {protocol}"
        )
        .into());
    }
    check_document_protocol(&handing.state, protocol)?;

    Faults::read().pause("before-freeze", &shared.socket.path);
    // Plugins' intents stop before anything is captured, so none acts on a pane after its
    // record was taken: a pane closed or typed into then would be in neither daemon's state.
    shared.plugins.freeze().map_err(Failure::ThisDaemon)?;
    shared.lock().stop_views();
    // The schedules too: a command started after this would be started again by the daemon
    // taking over, which reads the file as it stands now.
    if !shared.schedules.freeze() {
        return ours("the schedules could not be written for the new daemon");
    }
    // Only then are messages refused, since a plugin's refused post is never made again. The links
    // close after, or each would be dialed again at once.
    freeze_doorbell(shared, &handing.panes, writers)?;

    Faults::read().pause("before-hold", &shared.socket.path);
    // Every reader held first, and what they reported applied, before anything is captured:
    // a title or directory that changed after the capture would reach the replay but not the
    // record.
    for pane in &handing.panes {
        if !pane.io.hold_reader(STEP) {
            return ours(&format!("pane {}'s reader did not stop", pane.record.pane));
        }
    }
    let reports = shared.lock().reports();
    if Faults::read().has("report-before-settle") {
        reports.send(0, Reported::Title(String::new()));
    }
    if Faults::read().has("restart-before-settle") {
        for pane in &handing.panes {
            reports.send(pane.io.serial, Reported::RestartType { start_over: false });
        }
    }
    if !reports.settle(STEP) {
        return ours("what the panes reported was not applied in time");
    }
    // With every reader held nothing new is saved, so what is on disk as the new daemon takes
    // the directory is all this one writes there.
    if !shared.scrollback.flush(STEP) {
        return ours("the panes' scrollback was not saved in time");
    }
    shared.lock().recapture(handing).map_err(Failure::ThisDaemon)?;
    check_document_protocol(&handing.state, protocol)?;
    if let Some(canvas) = handing.canvases.iter().find(|pane| pane.canvas.recovering()) {
        return ours(&format!("canvas {} must be read back before handoff", canvas.record.pane));
    }

    // Every plugin stopped, with its state taken from memory, once nothing else changes: a
    // handler that ran after would change what the new daemon is not sent.
    let plugin_states = shared.plugins.quiesce().map_err(Failure::ThisDaemon)?;
    let plugin_states = if protocol.minor >= PLUGINS { plugin_states } else { Vec::new() };

    let live = LiveState::capture(shared, handing);
    send_session(&mut link, handing, &live, plugin_states, shared, protocol)?;

    for pane in &handing.panes {
        send_pane(&mut link, pane, protocol.minor >= PROGRAM_RESUME)?;
    }
    let canvases = handing.canvases.iter().map(|canvas| &canvas.record);
    let rows = handing.rows.iter().map(|rows| &rows.record);
    for record in canvases.chain(&handing.conversations).chain(rows) {
        send(
            &mut link,
            handoff::Message::Pane(Box::new(handoff::Pane {
                record: Some(record.clone()),
                ..Default::default()
            })),
        )?;
    }

    match receive(&mut link, "ready")? {
        handoff::Message::Ready(_) => {}
        other => return Err(unexpected("ready", &other).into()),
    }
    log::info(
        "daemon.handoff.committed",
        fields! { "successor_pid" => successor.as_ref().map_or(0, Child::id) },
    );
    // From here the new daemon writes the log's file; this one keeps its records to itself.
    if let Some(log) = &handing.log {
        log.withhold_file();
    }
    send(&mut link, handoff::Message::Commit(handoff::Commit {}))?;
    match receive(&mut link, "serving")? {
        handoff::Message::Serving(_) => {
            if protocol.minor >= CANVASES {
                send(&mut link, handoff::Message::Serving(handoff::Serving {}))?;
            }
            Ok((accepted, link))
        }
        other => Err(unexpected("serving", &other).into()),
    }
}

fn freeze_doorbell(
    shared: &Shared,
    panes: &[HandedPane],
    writers: &mut Vec<ParkedWriter>,
) -> Result<(), Failure> {
    if !shared.doorbell.freeze(shared, STEP) {
        return Err(Failure::ThisDaemon("the doorbell did not finish its current pass".into()));
    }
    shared.peers.close_all();
    Faults::read().pause("plugins-frozen", &shared.socket.path);

    let with_prompt_input: Vec<_> = {
        let messages = shared.messages();
        panes.iter().filter(|pane| messages.owns_prompt_input(&pane.record.pane)).collect()
    };
    let deadline = clock::machine_now() + STEP;
    for pane in with_prompt_input {
        let within = deadline.saturating_duration_since(clock::machine_now());
        let Some(writer) = pane.io.park_writer(within) else {
            return Err(Failure::ThisDaemon(format!(
                "pane {}'s writer did not stop",
                pane.record.pane
            )));
        };
        writers.push(writer);
    }
    Ok(())
}

/// Hands the retiring daemon's post-commit log lines to the successor over the handoff link and
/// waits for its acknowledgement so they are on disk before `hand_over` returns `Done`.
fn send_trailing_logs(link: &mut UnixStream, lines: &[String], protocol: proto::Version) -> bool {
    if protocol.minor < TRAILING_LOGS {
        return false;
    }
    let timeout = Duration::from_secs(2);
    let _ = link.set_read_timeout(Some(timeout));
    let _ = link.set_write_timeout(Some(timeout));
    let message = handoff::Message::TrailingLogs(handoff::TrailingLogs { lines: lines.to_vec() });
    if send(link, message).is_err() {
        return false;
    }
    matches!(receive(link, "trailing logs acknowledgement"), Ok(handoff::Message::TrailingLogs(_)))
}

#[derive(Serialize)]
struct SessionState<'a> {
    #[serde(flatten)]
    state: &'a persist::State,
    #[serde(flatten)]
    live: &'a LiveState,
}

#[derive(Default, Serialize, Deserialize)]
struct LiveState {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    resumes_left: HashMap<String, SavedResumeLeft>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    helper_groups: HashMap<String, i32>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    gave_way: HashMap<String, persist::Resume>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    prompt_inputs: HashMap<String, PromptInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    doorbell: Option<SavedDoorbell>,
}

impl LiveState {
    fn capture(shared: &Shared, handing: &mut Handing) -> Self {
        if Faults::read().has("legacy-session-state") {
            return Self::default();
        }
        let messages = shared.messages();
        Self {
            resumes_left: std::mem::take(&mut handing.resumes_left),
            helper_groups: std::mem::take(&mut handing.helper_groups),
            gave_way: std::mem::take(&mut handing.gave_way),
            doorbell: Some(messages.save_doorbell()),
            prompt_inputs: handing
                .panes
                .iter()
                .filter(|pane| messages.owns_prompt_input(&pane.record.pane))
                .map(|pane| (pane.record.pane.clone(), pane.io.prompt_input()))
                .collect(),
        }
    }
}

/// Sends the listening socket and the session, then plugin state and SSH forwards.
fn send_session(
    link: &mut UnixStream,
    handing: &Handing,
    live: &LiveState,
    plugin_states: Vec<(PluginIdentity, Vec<u8>)>,
    shared: &Shared,
    protocol: proto::Version,
) -> Result<(), String> {
    let forwards = shared.machine_links.forwards_for_handoff();
    let has_forwards = !forwards.entries.is_empty();
    if has_forwards && protocol.minor < proto::version::SSH_FORWARDS {
        return Err("the successor cannot carry active SSH forwards".into());
    }
    // A successor too old to be sent the workspace keeps no windows, and loses nothing: the
    // freeze wrote the file for whichever daemon next reads it.
    let workspace =
        shared.workspace.freeze().filter(|_| protocol.minor >= proto::version::WORKSPACE);
    let state = serde_json::to_vec(&SessionState { state: &handing.state, live })
        .map_err(|error| error.to_string())?;
    let socket = &shared.socket;
    fds::send(link, &[socket.listener.as_fd(), socket.lock.as_fd()])
        .map_err(|error| format!("could not send the socket: {error}"))?;
    let session = handoff::Session {
        state,
        app_manifests: handing
            .app_manifests
            .iter()
            .map(|(agent, toml)| proto::Manifest { agent: agent.clone(), toml: toml.clone() })
            .collect(),
        saving_stopped: !handing.persister.saving(),
        plugin_states: u32::try_from(plugin_states.len()).map_err(|error| error.to_string())?,
        has_forwards,
        has_workspace: workspace.is_some(),
    };
    send(link, handoff::Message::Session(session))?;
    for (plugin, json) in plugin_states {
        let state =
            handoff::PluginState { plugin: plugin.name.to_string(), json, source: plugin.source };
        send(link, handoff::Message::PluginState(state))?;
    }
    if has_forwards {
        send(link, handoff::Message::ForwardTable(forwards))?;
    }
    if let Some(workspace) = workspace {
        send(link, handoff::Message::Workspace(workspace))?;
    }
    Ok(())
}

fn check_document_protocol(state: &persist::State, protocol: proto::Version) -> Result<(), String> {
    if protocol.minor < FLOATING_PANES && state.has_floats() {
        return Err(format!(
            "a live or remembered float requires handoff protocol 1.{FLOATING_PANES}; the successor speaks {protocol}"
        ));
    }
    if protocol.minor < CONVERSATION_PANES && state.has_conversations() {
        return Err(format!(
            "a live or remembered conversation requires handoff protocol 1.{CONVERSATION_PANES}; the successor speaks {protocol}"
        ));
    }
    let typed: Vec<&str> = state
        .recorded_panes()
        .filter(|pane| pane.needs_types())
        .map(|pane| pane.name.as_str())
        .collect();
    if protocol.minor < PANE_TYPES && !typed.is_empty() {
        return Err(format!(
            "the types of panes {}, live or remembered, require handoff protocol 1.{PANE_TYPES}; the successor speaks {protocol}",
            typed.join(", ")
        ));
    }
    if protocol.minor < CANVASES && state.canvas_names().next().is_some() {
        return Err(format!(
            "a live or remembered canvas requires handoff protocol 1.{CANVASES}; the successor speaks {protocol}"
        ));
    }
    Ok(())
}

/// Runs the successor once with `--version`, before anything is paused, so a program that
/// cannot start - a bad build, a missing library, or macOS's first check of a new binary
/// outlasting a step - is refused here rather than partway through.
fn launch(program: &Path, patience: Duration) -> Result<(), String> {
    let started = clock::machine_now();
    let mut command = Command::new(program);
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::null());
    // As for the successor itself: none of this daemon's descriptors, since a pane's terminal
    // opened a moment before would stay open in the program; and none of the signals this
    // daemon blocks for its own handling, which would stay blocked in it so a stop could not
    // end it.
    let mut sealing = Sealing::prepare();
    // SAFETY: the closure runs in the child between fork and exec, and makes only
    // async-signal-safe calls: what `seal` calls, sigemptyset and sigprocmask.
    unsafe {
        command.pre_exec(move || {
            sealing.seal();
            let mut unblocked = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(unblocked.as_mut_ptr());
            if libc::sigprocmask(libc::SIG_SETMASK, unblocked.as_ptr(), std::ptr::null_mut()) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|error| format!("could not start it: {error}"))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < patience => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "it did not answer --version within {} s; nothing was handed over. A new \
                     binary is checked by macOS the first time it runs, which can take this long \
                     on a busy machine, so asking again may succeed",
                    patience.as_secs()
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for its --version: {error}"));
            }
        }
    };
    if !status.success() {
        return Err(format!("it answered --version with {status}; nothing was handed over"));
    }
    log::info(
        "daemon.handoff.launched",
        fields! {
            "program" => program.display(),
            "ms" => started.elapsed().as_millis(),
        },
    );
    Ok(())
}

/// Starts the successor, on its own session and with no signal blocked, with one end of a
/// socket pair as descriptor [`LINK`] and no other descriptor of this daemon's.
fn start(replacement: &Replacement, socket: &Path) -> Result<(UnixStream, Child), String> {
    let (link, theirs) = UnixStream::pair().map_err(|error| error.to_string())?;
    let mut command = Command::new(&replacement.program);
    command.arg("--socket").arg(socket).arg("--handoff").arg(LINK.to_string());
    // Said by this daemon about itself. The successor is the newer daemon an update brings, and
    // one that inherited the override would claim to be the daemon it replaced.
    command.env_remove(crate::server::VERSION_SAID);
    if let Some(data) = &replacement.data {
        command.arg("--data").arg(data);
    }
    // Given only by whoever started this daemon to read Zeno's own harnesses from somewhere
    // other than its install, as a test does, and meant for its successor as much.
    if let Some(extras) = crate::detect::extras_given() {
        command.arg("--extras").arg(extras);
    }
    command.stdin(Stdio::null());
    let passed = theirs.as_raw_fd();
    let mut sealing = Sealing::prepare();
    // SAFETY: the closure runs in the child between fork and exec, and makes only
    // async-signal-safe calls: what `seal` calls, dup2, fcntl, sigemptyset, sigprocmask and
    // setsid. `passed` stays open in the parent until the spawn returns.
    unsafe {
        command.pre_exec(move || {
            sealing.seal();
            // dup2 leaves the copy inheritable, but not when the two numbers are the same.
            if libc::dup2(passed, LINK) == -1 || libc::fcntl(LINK, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let mut unblocked = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(unblocked.as_mut_ptr());
            if libc::sigprocmask(libc::SIG_SETMASK, unblocked.as_ptr(), std::ptr::null_mut()) == -1
                || libc::setsid() == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().map_err(|error| format!("could not start it: {error}"))?;
    drop(theirs);
    for set in [link.set_read_timeout(Some(STEP)), link.set_write_timeout(Some(STEP))] {
        set.map_err(|error| error.to_string())?;
    }
    Ok((link, child))
}

// ---------------------------------------------------------------------------------------------
// Taking over

/// A daemon that has taken over and serves: what `main` waits on as it would for any daemon.
pub(crate) struct TakenOver {
    pub(crate) shared: Arc<Shared>,
    pub(crate) stop: Receiver<Stop>,
    pub(crate) persister: Arc<Persister>,
}

/// Takes the socket, the session and every pane from the daemon handing them over on `link`,
/// and serves once it commits. Any error before then leaves every pane with that daemon.
pub(crate) fn take_over(
    link: RawFd,
    socket: &Path,
    data: Option<&Path>,
    signals: libc::sigset_t,
) -> Result<TakenOver, String> {
    // SAFETY: the daemon that started this one passed its end of a socket pair as `link`, and
    // nothing else here uses that descriptor.
    let mut link = unsafe { UnixStream::from_raw_fd(link) };
    // SAFETY: fcntl on a descriptor this process owns.
    unsafe { libc::fcntl(link.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    // Each pane's reader is held before its pane is sent, which takes up to a step.
    link.set_read_timeout(Some(STEP * 3)).map_err(|error| error.to_string())?;
    let faults = Faults::read();
    let log = DaemonLog::start(socket, true);

    let offer = match receive(&mut link, "the offer")? {
        handoff::Message::Offer(offer) => offer,
        other => return Err(unexpected("the offer", &other)),
    };
    log::info(
        "daemon.handoff.taking_over",
        fields! {
            "from_pid" => offer.pid,
            "from_version" => offer.daemon_version,
            "panes" => offer.panes,
        },
    );
    let theirs = offer.protocol.unwrap_or_default();
    if !compatible(&PROTOCOL, &theirs) {
        return refuse(
            &mut link,
            format!("this daemon speaks protocol {PROTOCOL}, and the one handing over {theirs}"),
        );
    }
    if faults.has("refuse") {
        return refuse(&mut link, format!("{FAULT}=refuse"));
    }
    // What a daemon before 0.40.0 answers when the socket is full, and only the first time.
    if faults.has("refuse-full-socket-once")
        && std::fs::File::create_new(socket.with_extension("refused-once")).is_ok()
    {
        return refuse(&mut link, "Message too long (os error 40)".to_string());
    }
    let mut protocol = PROTOCOL;
    if faults.has("accept-1.16") {
        protocol.minor = CANVASES - 1;
    }
    if faults.has("accept-1.31") {
        protocol.minor = PANE_TYPES - 1;
    }
    let accept = handoff::Accept {
        protocol: Some(protocol),
        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    send(&mut link, handoff::Message::Accept(accept))?;
    faults.pause("after-accept", socket);

    let mut built = build(&mut link, socket, data, log)?;
    built.adopt(&mut link, offer.panes)?;
    let Built { shared, stopping, stop, persister, plugin_states, .. } = built;
    faults.pause("before-ready", socket);
    if faults.has("exit-before-ready") {
        std::process::exit(1);
    }
    send(&mut link, handoff::Message::Ready(handoff::Ready {}))?;

    let commit = receive(&mut link, "commit")
        .map_err(|why| format!("{why}; every pane stays with the daemon handing over"))?;
    if !matches!(commit, handoff::Message::Commit(_)) {
        return Err(unexpected("commit", &commit));
    }
    if let Some(log) = shared.lock().log() {
        log.write_file();
    }
    {
        let mut session = shared.lock();
        session.drop_resumes_left(clock::now());
        session.release_readers();
        if theirs.minor >= PANE_TYPES {
            session.wait_for_type_keys();
        }
    }
    shared.point_link();
    crate::serve(&shared, signals, stopping)?;
    faults.pause("before-serving", socket);
    if faults.has("exit-after-commit") {
        std::process::exit(1);
    }
    // This daemon holds every pane from the commit on, so a daemon handing over that has gone
    // since is no reason to stop: exiting now would hang up every pane with nobody to take them.
    confirm_and_receive_last(link, &shared, offer.pid, protocol, theirs);
    // Before Serving the predecessor can resume. A successor must not accept a write that
    // would change a shared document while the predecessor could still keep its old record.
    persister.arm();
    persister.changed();
    shared.start_doorbell();
    shared.telemetry.start();
    // Here too: until Serving the daemon handing over may resume, and the plugins' files are
    // still its own, as is running the code of the panes' types.
    shared.plugins.start(Arc::downgrade(&shared), crate::plugins::Started::Handoff, plugin_states);
    shared.work.took_over();
    shared.lock().start_views();
    shared.schedules.start(Arc::downgrade(&shared));
    crate::session::workspace::start(&shared);
    MachineLinks::start(&shared);
    start_for_tests(&shared);
    shared.socket.accepting.release();
    crate::daemon_log::lifecycle(
        "daemon.handoff.serving",
        fields! {
            "socket" => shared.socket.path.display(),
            "version" => env!("CARGO_PKG_VERSION"),
            "from_pid" => offer.pid,
            "from_version" => offer.daemon_version,
        },
    );
    Ok(TakenOver { shared, stop, persister })
}

/// Starts what only tests use, which does nothing in a daemon that no test started.
fn start_for_tests(shared: &Arc<Shared>) {
    #[cfg(debug_assertions)]
    crate::test_clock::serves(shared);
    crate::test_type::start(shared);
    crate::test_work::start(shared);
}

fn confirm_and_receive_last(
    mut link: UnixStream,
    shared: &Arc<Shared>,
    predecessor: u32,
    protocol: proto::Version,
    theirs: proto::Version,
) {
    let confirmation = protocol.minor >= CANVASES && theirs.minor >= CANVASES;
    if let Err(why) = confirm_serving(&mut link, predecessor, confirmation) {
        log::warn(
            "daemon.handoff.unconfirmed",
            fields! {
                "from_pid" => predecessor,
                "error" => why,
                "impact" => "none for the panes: this daemon serves every one of them; the \
                             request that asked for the handoff was not answered",
                "check" => "how the daemon handing over ended, on its stderr, since it went away \
                            between committing and exiting on its own",
            },
        );
        shared.lock().follow_type_keys(handoff::TypeKeys::default());
    } else if protocol.minor >= TRAILING_LOGS && theirs.minor >= TRAILING_LOGS {
        receive_last(link, shared, predecessor);
    }
}

fn confirm_serving(
    link: &mut UnixStream,
    predecessor: u32,
    confirmation: bool,
) -> Result<(), String> {
    let served = send(link, handoff::Message::Serving(handoff::Serving {})).and_then(|()| {
        if !confirmation {
            return Ok(false);
        }
        match receive(link, "confirmation of Serving")? {
            handoff::Message::Serving(_) => Ok(true),
            other => Err(unexpected("confirmation of Serving", &other)),
        }
    });
    if matches!(served, Ok(true)) {
        return Ok(());
    }
    // A predecessor that cannot confirm still decides whether to roll back. It either kills
    // this process or retires. After a commit, a successor whose parent died can serve alone.
    let deadline = clock::machine_now() + STEP;
    // SAFETY: getppid takes no arguments. An exited parent is replaced before it is reaped.
    while unsafe { libc::getppid() }.cast_unsigned() == predecessor {
        if clock::machine_now() >= deadline {
            return Err(format!(
                "{}the predecessor did not exit within {} s",
                served.err().map_or_else(String::new, |why| format!("{why}. ")),
                STEP.as_secs(),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    served.map(|_| ())
}

/// Receives what the retiring daemon sends as it goes, on a short-lived thread so the successor
/// starts serving immediately: its post-commit log lines, which keeps this daemon the only writer
/// of `daemon.log`, and then the keys that waited there for the panes' types.
fn receive_last(mut link: UnixStream, shared: &Arc<Shared>, predecessor: u32) {
    let receiving = Arc::clone(shared);
    let spawned = std::thread::Builder::new().name("handoff-last".to_string()).spawn(move || {
        let _ = link.set_read_timeout(Some(STEP * 2));
        let _ = link.set_write_timeout(Some(STEP));
        let mut last = receive(&mut link, "trailing logs");
        if let Ok(handoff::Message::TrailingLogs(trailing)) = &last {
            let log = receiving.lock().log();
            if let Some(log) = log {
                log.take_in_predecessor_log(&trailing.lines, predecessor);
            }
            let _ = send(
                &mut link,
                handoff::Message::TrailingLogs(handoff::TrailingLogs { lines: Vec::new() }),
            );
            last = receive(&mut link, "the types' keys");
        }
        let mut keys = handoff::TypeKeys::default();
        while let Ok(handoff::Message::TypeKeys(piece)) = last {
            keys.panes.extend(piece.panes);
            keys.more = piece.more;
            if !piece.more {
                break;
            }
            last = receive(&mut link, "the rest of the types' keys");
        }
        if keys.more {
            log::warn(
                "daemon.handoff.input_cut_short",
                fields! {
                    "from_pid" => predecessor,
                    "impact" => "some of the keys, pastes and drops that were given to panes of \
                                 plugins' types during the handoff were not done",
                    "check" => "`daemon.handoff.input_lost` from the daemon that handed over, or \
                                how it ended; what was typed has to be typed again",
                },
            );
        }
        receiving.lock().follow_type_keys(keys);
    });
    if spawned.is_err() {
        shared.lock().follow_type_keys(handoff::TypeKeys::default());
    }
}

/// The daemon this one becomes, built from the socket and the session handed over, with no pane
/// yet and nothing served.
struct Built {
    live: LiveState,
    shared: Arc<Shared>,
    stopping: Sender<Stop>,
    stop: Receiver<Stop>,
    persister: Arc<Persister>,
    tabs: Vec<persist::Tab>,
    /// Each pane as the state handed over keeps it, by name: what starts its agent's session
    /// again, and what the protocol's pane does not carry.
    saved: Vec<persist::Pane>,
    app_manifests: Vec<proto::Manifest>,
    /// Each plugin's state as the daemon handing over held it, written once this one serves.
    plugin_states: Vec<(PluginIdentity, Vec<u8>)>,
}

impl Built {
    fn adopt(&mut self, link: &mut UnixStream, panes: u32) -> Result<(), String> {
        if !self.app_manifests.is_empty() {
            self.shared.adopt_manifests(std::mem::take(&mut self.app_manifests));
        }
        adopt_panes(link, &self.shared, panes, &self.saved, &mut self.live)?;
        let mut missed = None;
        if let Some(mut doorbell) = self.live.doorbell.take() {
            missed = doorbell.missed.take();
            doorbell.restore_waits(&self.shared);
            self.shared.messages().adopt_doorbell(doorbell);
        }
        let open = self.shared.lock().open_panes();
        self.shared.messages().adopt_missed(missed, &open);
        // With no manifests from an app, the first load is still compiling on its own thread,
        // and nothing relabels the panes once it lands.
        self.shared.detecting.manifests_within(crate::control::MANIFESTS_PATIENCE);
        let tabs = {
            let mut session = self.shared.lock();
            session.say_whose_silence_has_an_adapter();
            session.drop_helpers_gone();
            session.mend_resumes();
            session.adopt_tabs(std::mem::take(&mut self.tabs))
        };
        tabs.or_else(|problem| refuse(link, problem))
    }
}

fn decode_state(
    link: &mut UnixStream,
    bytes: &[u8],
) -> Result<(Box<persist::State>, LiveState), String> {
    let state = match persist::parse(bytes) {
        persist::Loaded::State(state) => state,
        persist::Loaded::Newer(version) => {
            return refuse(
                link,
                format!("the session is in format {version}, newer than this daemon reads"),
            );
        }
        other => return refuse(link, format!("the session is not readable: {other:?}")),
    };
    match serde_json::from_slice(bytes) {
        Ok(live) => Ok((state, live)),
        Err(error) => refuse(link, format!("the live session state is not readable: {error}")),
    }
}

fn build(
    link: &mut UnixStream,
    socket: &Path,
    data: Option<&Path>,
    log: Option<Arc<DaemonLog>>,
) -> Result<Built, String> {
    let mut handed = fds::receive(link, 2)
        .map_err(|error| format!("the socket did not arrive: {error}"))?
        .into_iter();
    let (Some(listener), Some(lock)) = (handed.next(), handed.next()) else {
        unreachable!("receive checks the count")
    };
    let session = match receive(link, "the session")? {
        handoff::Message::Session(session) => session,
        other => return Err(unexpected("the session", &other)),
    };
    let mut plugin_states = Vec::new();
    for _ in 0..session.plugin_states {
        let state = match receive(link, "a plugin's state")? {
            handoff::Message::PluginState(state) => state,
            other => return Err(unexpected("a plugin's state", &other)),
        };
        match PluginId::new(&state.plugin) {
            Ok(name) => {
                let plugin = PluginIdentity { name, source: state.source };
                plugin_states.push((plugin, state.json));
            }
            Err(why) => return refuse(link, format!("a plugin's state was sent under {why}")),
        }
    }
    let forwards = receive_forward_table(link, session.has_forwards)?;
    let workspace = receive_workspace(link, session.has_workspace)?;
    let (mut state, live) = decode_state(link, &session.state)?;
    let data = match Data::locate(data) {
        Ok(data) => data,
        Err(problem) => return refuse(link, problem),
    };
    let socket = match Socket::new(socket.to_path_buf(), listener.into(), lock.into(), true) {
        Ok(socket) => socket,
        Err(error) => return refuse(link, format!("could not take the socket: {error}")),
    };
    let persister = Persister::new(persist::path_for(&socket.path), session.saving_stopped);
    state.adopt_work_history(persister.path());
    if session.saving_stopped {
        log::warn(
            "daemon.state.not_saving",
            fields! {
                "path" => persister.path().display(),
                "impact" => "the daemon handing over saved nothing over this file, and neither \
                             does this one; a restart brings back what the file held",
                "check" => "the handing daemon's log for why it stopped saving",
            },
        );
    }
    let saved = Saved {
        persister: Arc::clone(&persister),
        settings: Some(state.settings.clone()),
        pane_operations: state.pane_operations.clone(),
        closed_panes: state.closed_panes.clone(),
        restoring: false,
    };
    let places = Places::of_this_process(&socket.path, data, log);
    let (stopping, stop) = mpsc::channel();
    let inherited: Vec<_> = std::env::vars_os().collect();
    let shared = Shared::new(crate::instance(), stopping.clone(), inherited, places, saved, socket);
    if let Err(problem) = shared.machine_links.adopt_forwards(forwards) {
        return refuse(link, problem);
    }
    if let Some(workspace) = workspace
        && let Err(problem) = shared.workspace.adopt(workspace)
    {
        return refuse(link, problem);
    }
    let path = persister.path();
    let loaded = (!session.saving_stopped).then(|| persist::load_recorded_state(path));
    let known = matches!(loaded, Some(persist::Loaded::Nothing | persist::Loaded::State(_)));
    let state_on_disk = match &loaded {
        Some(persist::Loaded::State(state)) => Some(state.as_ref()),
        _ => None,
    };
    shared.canvases.initialize_saved(path, known, state_on_disk);

    Ok(Built {
        live,
        shared,
        stopping,
        stop,
        persister,
        tabs: state.tabs,
        saved: state.panes,
        app_manifests: session.app_manifests,
        plugin_states,
    })
}

fn receive_forward_table(
    link: &mut UnixStream,
    present: bool,
) -> Result<handoff::ForwardTable, String> {
    if !present {
        return Ok(handoff::ForwardTable::default());
    }
    match receive(link, "the SSH forwards")? {
        handoff::Message::ForwardTable(forwards) => Ok(forwards),
        other => Err(unexpected("the SSH forwards", &other)),
    }
}

fn receive_workspace(
    link: &mut UnixStream,
    present: bool,
) -> Result<Option<proto::WorkspaceSnapshot>, String> {
    if !present {
        return Ok(None);
    }
    match receive(link, "the workspace")? {
        handoff::Message::Workspace(workspace) => Ok(Some(workspace)),
        other => Err(unexpected("the workspace", &other)),
    }
}

/// Takes each pane as it arrives, and refuses the handoff at one this daemon cannot take.
fn adopt_panes(
    link: &mut UnixStream,
    shared: &Shared,
    panes: u32,
    saved: &[persist::Pane],
    live: &mut LiveState,
) -> Result<(), String> {
    if panes as usize != saved.len() {
        return refuse(
            link,
            format!("the offer named {panes} panes, and the session held {}", saved.len()),
        );
    }
    let mut remaining: HashMap<&str, &persist::Pane> =
        saved.iter().map(|pane| (pane.name.as_str(), pane)).collect();
    let terminal_count = saved.iter().filter(|pane| pane.grid.is_some()).count();
    for _ in 0..terminal_count {
        adopt_terminal(link, shared, &mut remaining, live)?;
    }
    for _ in terminal_count..saved.len() {
        adopt_programless(link, shared, &mut remaining)?;
    }
    if terminal_count < saved.len() {
        shared.lock().order_handed_panes(saved);
    }
    Ok(())
}

fn adopt_terminal(
    link: &mut UnixStream,
    shared: &Shared,
    remaining: &mut HashMap<&str, &persist::Pane>,
    live: &mut LiveState,
) -> Result<(), String> {
    let master = fds::receive(link, 1)
        .map_err(|error| format!("a pane's terminal did not arrive: {error}"))?
        .remove(0);
    let pane = match receive(link, "a pane")? {
        handoff::Message::Pane(pane) => pane,
        other => return Err(unexpected("a pane", &other)),
    };
    let pending_resume = take_pending_resume(link, pane.program_resume.as_ref())?;
    let mut replay = Vec::with_capacity(usize::try_from(pane.replay_length).unwrap_or(0));
    while (replay.len() as u64) < pane.replay_length {
        match receive(link, "a piece of replay")? {
            handoff::Message::ReplayPiece(piece) => replay.extend_from_slice(&piece),
            other => return Err(unexpected("a piece of replay", &other)),
        }
    }
    let grid = pane.grid.unwrap_or_default();
    let grid = Grid {
        cols: u16::try_from(grid.cols).unwrap_or(u16::MAX),
        rows: u16::try_from(grid.rows).unwrap_or(u16::MAX),
        width_px: u16::try_from(grid.width_px).unwrap_or(u16::MAX),
        height_px: u16::try_from(grid.height_px).unwrap_or(u16::MAX),
    };
    let block = pane.block.map(|block| {
        let notice = if block.person_told { BlockNotice::Posted } else { BlockNotice::Unsent };
        Block { since_ms: block.since_ms, notice }
    });
    let turn = (
        typed(pane.turn_typed_by()),
        pane.turn_ms_ago.and_then(|ms| clock::now().checked_sub(Duration::from_millis(ms.into()))),
    );
    let record = pane.record.unwrap_or_default();
    let wait_started_ms = pane.wait_started_ms.or_else(|| {
        record.facts.as_ref().and_then(|facts| facts.waiting.as_ref()).map(|_| clock::now_ms())
    });
    // The handoff carries a PTY ahead of each terminal frame and the session names its grid.
    // Its pane record may predate kind, but an explicit document kind contradicts the offer.
    let Some(saved) = remaining
        .remove(record.pane.as_str())
        .filter(|saved| saved.grid.is_some() && (record.kind.is_none() || record.is_terminal()))
    else {
        return refuse(link, format!("terminal {} does not match the handed session", record.pane));
    };
    let resume = saved.resume.as_ref();
    let resume_left = live.resumes_left.remove(&record.pane).and_then(SavedResumeLeft::restore);
    let helper_group = live.helper_groups.remove(&record.pane);
    let gave_way = live.gave_way.remove(&record.pane);
    let prompt_input = live.prompt_inputs.remove(&record.pane);
    let quiet_before_orphaned = saved.quiet_before_orphaned;
    let kept_after_parent_closed = saved.kept_after_parent_closed;
    let hidden_from = saved.hidden_from.as_ref();
    let typed = saved.typed.as_ref();
    let adopted = shared.lock().adopt(
        record,
        grid,
        master,
        pane.process,
        &replay,
        Resuming {
            detection: pane.detection.as_ref(),
            program_status_group: pane.program_status_group,
            shell_integrated: pane.shell_integrated,
            program_resume: pane.program_resume.as_ref(),
            pending_resume,
            turns: Turns {
                wait_declared: pane.wait_declared.unwrap_or(Turns::default().wait_declared),
                reports_turns: pane.reports_turns,
                wait_on_screen: false,
                wait_carried: pane.wait_carried.unwrap_or(false),
                wait_serial: 0,
                wait_started_ms,
                wait_process_started: None,
                finished_before: false,
            },
            session_id: pane.session.as_deref(),
            resume,
            resume_left,
            helper_group,
            gave_way,
            prompt_input,
            crash_resume: saved.crash_resume.as_ref(),
            oldest_row: pane.oldest_row,
            block,
            turn,
            work_before_turn: pane.work_before_turn,
            quiet_before_orphaned,
            kept_after_parent_closed,
            hidden_from,
            typed,
            episodes: &saved.episodes,
            delegations: &pane.delegations,
        },
    );
    adopted.or_else(|problem| refuse(link, problem))
}

fn adopt_programless(
    link: &mut UnixStream,
    shared: &Shared,
    remaining: &mut HashMap<&str, &persist::Pane>,
) -> Result<(), String> {
    let mut pane = match receive(link, "the record of a pane with no program")? {
        handoff::Message::Pane(pane) => pane,
        other => return Err(unexpected("the record of a pane with no program", &other)),
    };
    let Some(mut record) = pane.record.take() else {
        return refuse(link, "the record of a pane with no program is missing".to_string());
    };
    record.fill_type();
    let name = record.pane.clone();
    if *pane != handoff::Pane::default() {
        return refuse(link, format!("pane {name} runs no program and carries terminal state"));
    }
    let Some(saved) = remaining.remove(name.as_str()) else {
        return refuse(link, format!("pane {name} does not match the handed session"));
    };
    let document = match saved_document(saved, &shared.canvases) {
        Ok(document) => document,
        Err(error) => return refuse(link, format!("could not read canvas {name}: {error}")),
    };
    let expected = Programless::saved(saved, document.as_ref());
    if (&record.kind, &record.r#type) != (&expected.record.kind, &expected.record.r#type) {
        return refuse(link, format!("pane {name} does not match its handed record"));
    }
    let adopted = shared.lock().adopt_programless(Programless { record, ..expected });
    adopted.or_else(|problem| refuse(link, problem))
}

fn send_pane(link: &mut UnixStream, pane: &HandedPane, carries_resume: bool) -> Result<(), String> {
    let name = &pane.record.pane;
    let (replay, grid) = pane.io.replay();
    let (turn_by, turn_ago) = pane.io.carried_turn(clock::now());
    let mut record = pane.record.clone();
    if let Some(live) = pane.io.last_input_at_ms()
        && record.last_input_at_ms.is_none_or(|recorded| live > recorded)
    {
        record.last_input_at_ms = Some(live);
    }
    fds::send(link, &[pane.io.master()])
        .map_err(|error| format!("could not send pane {name}'s terminal: {error}"))?;
    let grid = proto::Grid {
        cols: grid.cols.into(),
        rows: grid.rows.into(),
        width_px: grid.width_px.into(),
        height_px: grid.height_px.into(),
    };
    let (program_status_group, shell_integrated) = {
        let screen = pane.io.screen();
        let status = &screen.program_status;
        crate::program_status::apply_to_pane(&mut record, status.records());
        (status.foreground_job(), status.shell_integrated())
    };
    let resume = if carries_resume {
        pane.io.program_resume_handoff().map_err(|error| {
            format!("could not carry pane {name}'s pending program resume: {error}")
        })?
    } else {
        None
    };
    let (program_resume, pending_resume) =
        resume.map_or((None, None), |resume| (Some(resume.report), resume.pending_fd));
    send(
        link,
        handoff::Message::Pane(Box::new(handoff::Pane {
            record: Some(record),
            program_status_group,
            shell_integrated,
            program_resume,
            grid: Some(grid),
            process: pane.process,
            replay_length: replay.len() as u64,
            detection: pane.io.carried_detection(),
            wait_declared: Some(pane.turns.wait_declared),
            wait_carried: Some(pane.turns.wait_carried),
            turn_typed_by: typed_by(turn_by).into(),
            turn_ms_ago: turn_ago.map(|ago| u32::try_from(ago.as_millis()).unwrap_or(u32::MAX)),
            work_before_turn: pane.work_before_turn,
            reports_turns: pane.turns.reports_turns,
            session: pane.session_id.clone(),
            oldest_row: pane.io.screen().handed_over_oldest_row(),
            parent_told: handoff::Told::Nothing.into(),
            stalls_told: Vec::new(),
            block: pane.block.map(|block| handoff::Block {
                since_ms: block.since_ms,
                person_told: block.notice == BlockNotice::Posted,
            }),
            wait_started_ms: pane.turns.wait_started_ms,
            wait_noticed: false,
            delegations: pane.delegations.clone(),
        })),
    )?;
    if let Some(pending) = pending_resume {
        fds::send(link, &[pending.as_fd()]).map_err(|error| {
            format!("could not send pane {name}'s pending program resume: {error}")
        })?;
    }
    for piece in replay.chunks(PIECE) {
        send(link, handoff::Message::ReplayPiece(piece.to_vec()))?;
    }
    Ok(())
}

fn take_pending_resume(
    link: &UnixStream,
    resume: Option<&handoff::ProgramResume>,
) -> Result<Option<crate::program_resume::Pending>, String> {
    let Some(pending) = resume.and_then(|resume| resume.pending.as_ref()) else { return Ok(None) };
    let fd = fds::receive(link, 1)
        .map_err(|error| format!("a pane's pending program resume did not arrive: {error}"))?
        .remove(0);
    crate::program_resume::Pending::adopt(pending, fd)
        .map(Some)
        .ok_or_else(|| "a pane's pending program resume is invalid".to_string())
}

fn typed_by(by: Option<TypedBy>) -> handoff::TypedBy {
    match by {
        None => handoff::TypedBy::Nobody,
        Some(TypedBy::Someone) => handoff::TypedBy::Someone,
        Some(TypedBy::Doorbell) => handoff::TypedBy::Doorbell,
        Some(TypedBy::Chore) => handoff::TypedBy::Chore,
    }
}

fn typed(by: handoff::TypedBy) -> Option<TypedBy> {
    match by {
        handoff::TypedBy::Nobody => None,
        handoff::TypedBy::Someone => Some(TypedBy::Someone),
        handoff::TypedBy::Doorbell => Some(TypedBy::Doorbell),
        handoff::TypedBy::Chore => Some(TypedBy::Chore),
    }
}

/// Tells the daemon handing over why this one will not take over, and says the same here.
fn refuse<T>(link: &mut UnixStream, reason: String) -> Result<T, String> {
    log::warn(
        "daemon.handoff.refused",
        fields! {
            "reason" => reason,
            "impact" => "every pane stays with the daemon handing over, which goes on serving",
        },
    );
    let _ = send(link, handoff::Message::Refused(handoff::Refused { reason: reason.clone() }));
    Err(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_legacy_session_payload_loads_without_live_state() {
        let bytes = include_bytes!("../../tests/fixtures/state-v1.json");
        let persist::Loaded::State(state) = persist::parse(bytes) else {
            panic!("the legacy session's pane state should load");
        };
        assert!(!state.panes.is_empty());

        let live: LiveState = serde_json::from_slice(bytes).expect("optional handoff state");
        assert!(live.resumes_left.is_empty());
        assert!(live.helper_groups.is_empty());
        assert!(live.prompt_inputs.is_empty());
        assert!(live.doorbell.is_none());
    }

    #[test]
    fn waiting_input_goes_in_pieces_that_keep_each_panes_order() {
        let paste = |text: String| proto::InputEvent {
            input: Some(proto::input_event::Input::Paste(proto::input_event::Paste {
                text,
                confirmed: false,
            })),
            ..Default::default()
        };
        let of = |pane: &str, lengths: &[usize]| handoff::type_keys::PaneKeys {
            pane: pane.to_string(),
            events: lengths.iter().map(|length| paste("x".repeat(*length))).collect(),
        };
        let lengths = |pieces: &[handoff::TypeKeys], of: &str| -> Vec<usize> {
            let panes = pieces.iter().flat_map(|piece| &piece.panes).filter(|keys| keys.pane == of);
            let events = panes.flat_map(|keys| &keys.events);
            events
                .map(|event| match &event.input {
                    Some(proto::input_event::Input::Paste(paste)) => paste.text.len(),
                    _ => 0,
                })
                .collect()
        };
        let (first, second) = ([400, 300, 200, 5000, 1], [10, 900]);
        let keys = handoff::TypeKeys {
            panes: vec![of("p1", &first), of("p2", &second)],
            ..Default::default()
        };
        let pieces = in_pieces(keys, 1000);
        assert_eq!((lengths(&pieces, "p1"), lengths(&pieces, "p2")), (first.into(), second.into()));
        let (last, before) = pieces.split_last().unwrap();
        assert!(!last.more && before.iter().all(|piece| piece.more));
        for piece in &pieces {
            let events: usize = piece.panes.iter().map(|keys| keys.events.len()).sum();
            assert!(events == 1 || piece.encoded_len() <= 1000, "{}", piece.encoded_len());
        }

        let none = in_pieces(handoff::TypeKeys::default(), 1000);
        assert_eq!(none, [handoff::TypeKeys::default()], "the new daemon waits for one");
    }
}
