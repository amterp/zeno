//! `zeno events`: stream the daemon API's pane and linked-machine updates as NDJSON (or
//! one-line human summaries).
//!
//! A thin client of `api.subscribe` (`proto/zeno_api.proto`). Connects straight to this
//! machine's daemon socket, subscribes to panes, machines, and, in JSON mode, plugins. Prints the
//! snapshot first and each update as the daemon sends it until stopped or ended.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use zeno_api as api;
use zeno_api::connection::{self, HandshakeError};
use zeno_api::json::message_json;

use crate::plugins::printable;
use crate::{Trouble, daemon};

/// Bounded wait for handshake and the initial subscribe snapshot so a wedged daemon fails fast.
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to this machine's daemon and streams pane events to `out`. JSON mode includes plugins.
///
/// Returns `Ok(())` only when the reader closes stdout (broken pipe). Any daemon refusal,
/// disconnect, or `Ended` frame returns `Err(Trouble)` after flushing any final `ended` line.
pub fn run(
    environment: &BTreeMap<String, String>,
    json_mode: bool,
    out: &mut impl Write,
    stdout_fd: Option<RawFd>,
) -> Result<(), Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let (mut stream, welcome) = connect(&socket)?;
    let daemon_api = welcome.api.unwrap_or(api::version::API);

    let mut topics = vec![api::Topic::Panes.into(), api::Topic::Machines.into()];
    if json_mode {
        topics.push(api::Topic::Plugins.into());
    }
    let subscribe = api::Request {
        correlation: "1".to_string(),
        request: Some(api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Subscribe(api::Subscribe { topics })),
        })),
    };
    connection::send(&mut stream, &subscribe).map_err(|error| {
        Trouble::Unreachable(format!(
            "could not send api.subscribe to {}: {error}",
            socket.display()
        ))
    })?;

    let snapshot = read_snapshot(&mut stream, &socket)?;
    if !emit_line(out, &format_snapshot(&snapshot, daemon_api, json_mode))? {
        return Ok(());
    }

    // Streaming runs indefinitely until the reader stops or the daemon ends the connection.
    let _ = stream.set_read_timeout(None);
    let watcher = stdout_fd.and_then(|fd| PipeWatcher::new(stream.as_raw_fd(), fd));

    loop {
        if let Some(watcher) = watcher.as_ref()
            && matches!(watcher.wait(), WaitNext::StdoutClosed)
        {
            return Ok(());
        }
        let message = match connection::receive::<api::DaemonMessage>(&mut stream) {
            Ok(Some(message)) => message,
            Ok(None) => {
                return Err(Trouble::Unreachable(
                    "the daemon closed the event stream without saying why; reconnect and \
                     resubscribe to reconcile from a fresh snapshot."
                        .to_string(),
                ));
            }
            Err(error) => {
                return Err(Trouble::Unreachable(format!(
                    "the event stream ended unexpectedly ({error}); reconnect and resubscribe to \
                     reconcile from a fresh snapshot."
                )));
            }
        };
        match message.message {
            Some(api::daemon_message::Message::Event(event)) => {
                if let Some(line) = format_event(&event, json_mode)
                    && !emit_line(out, &line)?
                {
                    return Ok(());
                }
            }
            Some(api::daemon_message::Message::Ended(ended)) => {
                if !emit_line(out, &format_ended(&ended, json_mode))? {
                    return Ok(());
                }
                return Err(Trouble::Unreachable(ended_message(&ended)));
            }
            Some(
                api::daemon_message::Message::Answer(_)
                | api::daemon_message::Message::OverlayFeedback(_),
            )
            | None => {}
        }
    }
}

enum WaitNext {
    SocketReady,
    StdoutClosed,
}

fn is_pipe_or_socket(fd: RawFd) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `stat.as_mut_ptr()` points to valid writable storage for `libc::fstat`.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstat` succeeded, so `stat` is initialized.
    let mode = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
    mode == libc::S_IFIFO || mode == libc::S_IFSOCK
}

/// Watches the daemon socket alongside a piped stdout so a downstream reader closing its end
/// (such as `| head -n 1`) ends the command promptly even while the daemon is quiet.
#[cfg(target_os = "macos")]
struct PipeWatcher {
    kq: RawFd,
}

#[cfg(target_os = "macos")]
impl PipeWatcher {
    fn new(socket_fd: RawFd, stdout_fd: RawFd) -> Option<Self> {
        if !is_pipe_or_socket(stdout_fd) {
            return None;
        }
        let socket_ident = usize::try_from(socket_fd).ok()?;
        let stdout_ident = usize::try_from(stdout_fd).ok()?;
        // SAFETY: `kqueue` takes no pointers and returns a new file descriptor or -1.
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            return None;
        }
        let changes = [
            libc::kevent {
                ident: socket_ident,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
            libc::kevent {
                ident: stdout_ident,
                filter: libc::EVFILT_WRITE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
        ];
        // SAFETY: `kq` is open, `changes` points to two initialized `kevent` structs, and
        // `eventlist` is null with `nevents == 0`.
        let registered = unsafe {
            libc::kevent(kq, changes.as_ptr(), 2, std::ptr::null_mut(), 0, std::ptr::null())
        };
        if registered < 0 {
            // SAFETY: `kq` is an open descriptor owned by this call.
            unsafe { libc::close(kq) };
            return None;
        }
        Some(Self { kq })
    }

    fn wait(&self) -> WaitNext {
        let mut events = [libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        }; 2];
        loop {
            // SAFETY: `self.kq` is open and `events` provides storage for two `kevent` entries.
            let ready = unsafe {
                libc::kevent(self.kq, std::ptr::null(), 0, events.as_mut_ptr(), 2, std::ptr::null())
            };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return WaitNext::SocketReady;
            }
            let count = usize::try_from(ready).unwrap_or(0).min(events.len());
            if events[..count].iter().any(|event| {
                event.filter == libc::EVFILT_WRITE
                    && (event.flags & (libc::EV_EOF | libc::EV_ERROR)) != 0
            }) {
                return WaitNext::StdoutClosed;
            }
            if events[..count].iter().any(|event| event.filter == libc::EVFILT_READ) {
                return WaitNext::SocketReady;
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for PipeWatcher {
    fn drop(&mut self) {
        // SAFETY: `self.kq` is an open descriptor owned exclusively by `PipeWatcher`.
        unsafe { libc::close(self.kq) };
    }
}

#[cfg(not(target_os = "macos"))]
struct PipeWatcher {
    socket_fd: RawFd,
    stdout_fd: RawFd,
}

#[cfg(not(target_os = "macos"))]
impl PipeWatcher {
    fn new(socket_fd: RawFd, stdout_fd: RawFd) -> Option<Self> {
        is_pipe_or_socket(stdout_fd).then_some(Self { socket_fd, stdout_fd })
    }

    fn wait(&self) -> WaitNext {
        loop {
            let mut fds = [
                libc::pollfd { fd: self.socket_fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.stdout_fd, events: 0, revents: 0 },
            ];
            // SAFETY: `fds` points to two initialized `pollfd` structs.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return WaitNext::SocketReady;
            }
            if (fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                return WaitNext::StdoutClosed;
            }
            if fds[0].revents != 0 {
                return WaitNext::SocketReady;
            }
        }
    }
}

pub(crate) fn connect(socket: &Path) -> Result<(UnixStream, api::Welcome), Trouble> {
    let mut stream = UnixStream::connect(socket).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => Trouble::Unreachable(crate::dial::not_permitted(
            &format!("the zeno-daemon at {}", socket.display()),
            &error,
        )),
        _ => Trouble::Unreachable(format!(
            "no zeno-daemon answered at {} ({error}). One runs while Zeno does; set ${} to \
             reach another.",
            socket.display(),
            daemon::SOCKET,
        )),
    })?;
    let _ = stream.set_read_timeout(Some(SETUP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SETUP_TIMEOUT));
    let client =
        api::Client { name: "zeno-cli".to_string(), version: env!("CARGO_PKG_VERSION").into() };
    let welcome = connection::open(&mut stream, client).map_err(|error| match error {
        HandshakeError::Refused(refused) => Trouble::Refused(format!(
            "the zeno-daemon at {} refused the API handshake: {}",
            socket.display(),
            refused.reason
        )),
        HandshakeError::Unreadable(why) => Trouble::Refused(why),
        HandshakeError::Unreachable(why) | HandshakeError::Garbled(why) => Trouble::Unreachable(
            format!("no zeno-daemon answered the API handshake at {} ({why}).", socket.display()),
        ),
    })?;
    Ok((stream, welcome))
}

fn read_snapshot(stream: &mut UnixStream, socket: &Path) -> Result<api::Snapshot, Trouble> {
    loop {
        let message = match connection::receive::<api::DaemonMessage>(stream) {
            Ok(Some(message)) => message,
            Ok(None) => {
                return Err(Trouble::Unreachable(format!(
                    "the zeno-daemon at {} hung up before answering api.subscribe.",
                    socket.display()
                )));
            }
            Err(error) => {
                return Err(Trouble::Unreachable(format!(
                    "could not read api.subscribe answer from {}: {error}",
                    socket.display()
                )));
            }
        };
        match message.message {
            Some(api::daemon_message::Message::Answer(answer)) => {
                if answer.outcome() != api::Outcome::Done {
                    let why = if answer.reason.is_empty() {
                        format!("api.subscribe returned {:?}", answer.outcome())
                    } else {
                        answer.reason
                    };
                    return Err(Trouble::Refused(format!(
                        "the zeno-daemon refused api.subscribe: {why}"
                    )));
                }
                match answer.detail {
                    Some(api::answer::Detail::Snapshot(snapshot)) => return Ok(snapshot),
                    _ => {
                        return Err(Trouble::Unreachable(
                            "api.subscribe answered DONE without a snapshot.".to_string(),
                        ));
                    }
                }
            }
            Some(api::daemon_message::Message::Ended(ended)) => {
                return Err(Trouble::Unreachable(ended_message(&ended)));
            }
            Some(
                api::daemon_message::Message::Event(_)
                | api::daemon_message::Message::OverlayFeedback(_),
            )
            | None => {}
        }
    }
}

/// Writes and flushes one line; returns `Ok(false)` when the downstream reader closed the pipe.
fn emit_line(out: &mut impl Write, line: &str) -> Result<bool, Trouble> {
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(Trouble::Unreachable(format!("could not write event stream: {error}"))),
    }
}

fn format_snapshot(snapshot: &api::Snapshot, daemon_api: api::Version, json_mode: bool) -> String {
    if json_mode {
        snapshot_json(snapshot, daemon_api).to_string()
    } else {
        format!(
            "snapshot  api={}  daemon_api={daemon_api}  epoch={}  through={}  sources={}  panes={}",
            api::version::API,
            snapshot.epoch,
            snapshot.through,
            snapshot.sources.len(),
            snapshot.panes.len(),
        )
    }
}

fn format_event(event: &api::Event, json_mode: bool) -> Option<String> {
    if json_mode { event_json(event).map(|value| value.to_string()) } else { event_text(event) }
}

fn format_ended(ended: &api::Ended, json_mode: bool) -> String {
    if json_mode {
        ended_json(ended).to_string()
    } else {
        let reason = ended_reason(ended.reason());
        let action = if should_resubscribe(ended.reason()) { "  resubscribe" } else { "" };
        format!("ended  {reason}  epoch={}  reached={}{action}", ended.epoch, ended.reached)
    }
}

fn ended_message(ended: &api::Ended) -> String {
    let detail =
        if ended.detail.is_empty() { String::new() } else { format!(" ({})", ended.detail) };
    match ended.reason() {
        api::ended::Reason::FellBehind => format!(
            "event stream ended: fell behind at event {} (epoch {}){detail}. Changes since were \
             dropped; run `zeno events` again and reconcile from its new snapshot.",
            ended.reached, ended.epoch
        ),
        api::ended::Reason::Replaced => format!(
            "event stream ended: a newer daemon took over at event {} (epoch {}){detail}. Run \
             `zeno events` again to follow the new daemon.",
            ended.reached, ended.epoch
        ),
        api::ended::Reason::Stopping => format!(
            "event stream ended: the daemon is stopping at event {} (epoch {}){detail}.",
            ended.reached, ended.epoch
        ),
        api::ended::Reason::Unspecified => format!(
            "event stream ended at event {} (epoch {}){detail}.",
            ended.reached, ended.epoch
        ),
    }
}

fn should_resubscribe(reason: api::ended::Reason) -> bool {
    matches!(reason, api::ended::Reason::FellBehind | api::ended::Reason::Replaced)
}

fn ended_reason(reason: api::ended::Reason) -> &'static str {
    match reason {
        api::ended::Reason::Unspecified => "unspecified",
        api::ended::Reason::FellBehind => "fell_behind",
        api::ended::Reason::Replaced => "replaced",
        api::ended::Reason::Stopping => "stopping",
    }
}

pub(crate) fn snapshot_json(snapshot: &api::Snapshot, daemon_api: api::Version) -> Value {
    let mut document = json!({
        "type": "snapshot",
        "api": api::version::API.to_string(),
        "daemon_api": daemon_api.to_string(),
        "epoch": snapshot.epoch,
        "through": snapshot.through,
        "sources": snapshot.sources.iter().map(source_status_json).collect::<Vec<_>>(),
        "panes": snapshot.panes.iter().map(pane_json).collect::<Vec<_>>(),
    });
    if snapshot.topics.contains(&api::Topic::Machines.into()) {
        document["machine_links"] = json!(
            snapshot
                .machine_links
                .iter()
                .map(|link| message_json("zeno.api.MachineLink", link))
                .collect::<Vec<_>>()
        );
    }
    if snapshot.topics.contains(&api::Topic::Plugins.into()) {
        document["plugin_records"] = json!(
            snapshot
                .plugin_records
                .iter()
                .map(|record| message_json("zeno.api.PluginRecord", record))
                .collect::<Vec<_>>()
        );
    }
    document
}

pub(crate) fn event_json(event: &api::Event) -> Option<Value> {
    let source = event.source.as_ref().map(source_json);
    match event.event.as_ref()? {
        api::event::Event::PaneAppeared(appeared) => Some(json!({
            "type": "pane_appeared",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "pane": appeared.pane.as_deref().map(pane_json),
        })),
        api::event::Event::PaneChanged(changed) => Some(json!({
            "type": "pane_changed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "pane": changed.pane.as_deref().map(pane_json),
        })),
        api::event::Event::PaneClosed(closed) => Some(json!({
            "type": "pane_closed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "pane": closed.pane,
            "reason": closed.reason,
            "by": closed.by,
        })),
        api::event::Event::PaneTypeEvent(told) => Some(json!({
            "type": "pane_type_event",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "event": message_json("zeno.api.PaneTypeEvent", told),
        })),
        api::event::Event::SourceChanged(changed) => Some(json!({
            "type": "source_changed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "status": changed.status.as_ref().map(source_status_json),
        })),
        api::event::Event::MachineLinkChanged(changed) => Some(json!({
            "type": "machine_link_changed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "machine_link": message_json("zeno.api.MachineLinkChanged", changed),
        })),
        api::event::Event::MachineRemoved(removed) => Some(json!({
            "type": "machine_removed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "removed_source": removed.source.as_ref().map(source_json),
        })),
        api::event::Event::PluginRecordSet(record) => Some(json!({
            "type": "plugin_record_set",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "record": message_json("zeno.api.PluginRecord", record),
        })),
        api::event::Event::PluginRecordRemoved(record) => Some(json!({
            "type": "plugin_record_removed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "record": message_json("zeno.api.PluginRecordRemoved", record),
        })),
        api::event::Event::PluginEvent(publication) => Some(json!({
            "type": "plugin_event",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "event": message_json("zeno.api.PluginEvent", publication),
        })),
        api::event::Event::IntentEnded(ended) => Some(json!({
            "type": "intent_ended",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "intent": message_json("zeno.api.IntentEnded", ended),
        })),
        // Other topics are not subscribed here; unknown future arms are skipped per API contract.
        _ => None,
    }
}

pub(crate) fn ended_json(ended: &api::Ended) -> Value {
    let Value::Object(mut map) = message_json("zeno.api.Ended", ended) else {
        unreachable!("Ended projects to a JSON object");
    };
    map.insert("type".to_string(), json!("ended"));
    map.insert("resubscribe".to_string(), json!(should_resubscribe(ended.reason())));
    Value::Object(map)
}

fn event_text(event: &api::Event) -> Option<String> {
    match event.event.as_ref()? {
        api::event::Event::PaneAppeared(appeared) => {
            let pane = appeared.pane.as_deref()?;
            Some(format!(
                "{}  pane_appeared  {}  {}  {}",
                event.number,
                pane_label(pane),
                pane_state(pane.state()),
                pane.pane,
            ))
        }
        api::event::Event::PaneChanged(changed) => {
            let pane = changed.pane.as_deref()?;
            Some(format!(
                "{}  pane_changed  {}  {}  {}",
                event.number,
                pane_label(pane),
                pane_state(pane.state()),
                pane.pane,
            ))
        }
        api::event::Event::PaneClosed(closed) => {
            Some(format!("{}  pane_closed  {}", event.number, closed.pane))
        }
        api::event::Event::PaneTypeEvent(told) => {
            use api::pane_type_event::What;
            let what = match told.what.as_ref()? {
                What::Event(event) => format!("event  {}", printable(&event.name)),
                What::Field(field) => format!("field  {}", printable(field)),
            };
            Some(format!("{}  pane_type_event  {}  {what}", event.number, told.pane))
        }
        api::event::Event::SourceChanged(changed) => {
            let status = changed.status.as_ref()?;
            let daemon = status.source.as_ref().map_or("", |source| source.daemon.as_str());
            Some(format!(
                "{}  source_changed  {daemon}  {}",
                event.number,
                source_state(status.state()),
            ))
        }
        api::event::Event::MachineLinkChanged(changed) => {
            let link = changed.link.as_ref()?;
            if changed.removed {
                Some(format!("{}  machine_link_changed  {}  removed", event.number, link.name))
            } else if link.detail.is_empty() {
                Some(format!(
                    "{}  machine_link_changed  {}  {}",
                    event.number,
                    link.name,
                    machine_link_state(link.state()),
                ))
            } else {
                Some(format!(
                    "{}  machine_link_changed  {}  {}  {}",
                    event.number,
                    link.name,
                    machine_link_state(link.state()),
                    link.detail,
                ))
            }
        }
        api::event::Event::MachineRemoved(removed) => {
            let daemon = removed.source.as_ref().map_or("", |source| source.daemon.as_str());
            Some(format!("{}  machine_removed  {daemon}", event.number))
        }
        api::event::Event::IntentEnded(ended) => Some(format!(
            "{}  intent_ended  {}  {}  {}  {}",
            event.number, ended.verb, ended.outcome, ended.operation, ended.pane,
        )),
        _ => None,
    }
}

fn pane_label(pane: &api::Pane) -> &str {
    pane.callsign.as_deref().unwrap_or(&pane.pane)
}

fn source_json(source: &api::Source) -> Value {
    message_json("zeno.api.Source", source)
}

fn source_status_json(status: &api::SourceStatus) -> Value {
    message_json("zeno.api.SourceStatus", status)
}

fn source_state(state: api::SourceState) -> &'static str {
    match state {
        api::SourceState::Unspecified => "unspecified",
        api::SourceState::Current => "current",
        api::SourceState::Restoring => "restoring",
        api::SourceState::CatchingUp => "catching_up",
        api::SourceState::Unreachable => "unreachable",
        api::SourceState::TooOld => "too_old",
    }
}

fn machine_link_state(state: api::MachineLinkState) -> &'static str {
    match state {
        api::MachineLinkState::Unspecified => "unspecified",
        api::MachineLinkState::Connecting => "connecting",
        api::MachineLinkState::Connected => "connected",
        api::MachineLinkState::Unreachable => "unreachable",
        api::MachineLinkState::AuthenticationFailed => "authentication_failed",
        api::MachineLinkState::HostKeyFailed => "host_key_failed",
        api::MachineLinkState::TooOld => "too_old",
    }
}

fn pane_json(pane: &api::Pane) -> Value {
    message_json("zeno.api.Pane", pane)
}

fn pane_state(state: api::PaneState) -> &'static str {
    match state {
        api::PaneState::Unspecified => "unspecified",
        api::PaneState::Unknown => "unknown",
        api::PaneState::Working => "working",
        api::PaneState::Blocked => "blocked",
        api::PaneState::Idle => "idle",
        api::PaneState::Waiting => "waiting",
        api::PaneState::Stuck => "stuck",
        api::PaneState::Done => "done",
        api::PaneState::Unreachable => "unreachable",
        api::PaneState::Crashed => "crashed",
    }
}

#[cfg(test)]
mod tests {
    mod golden;

    use std::collections::HashMap;

    use super::*;

    fn sample_pane() -> api::Pane {
        let mut other = HashMap::new();
        other.insert("branch".to_string(), "main".to_string());
        let mut status = api::ProgramStatus {
            id: "build/test".to_string(),
            progress_percent: Some(50),
            app: "ci".to_string(),
            title: "Tests".to_string(),
            message: "Failed".to_string(),
            since_ms: 1_700_000_006_000,
            ..api::ProgramStatus::default()
        };
        status.set_state(api::program_status::State::Error);
        status.set_kind(api::program_status::Kind::Permission);
        status.set_source(api::StateSource::Osc7501);
        let mut pane = api::Pane {
            pane: "p1".to_string(),
            source: Some(api::Source { daemon: "d1".to_string(), instance: 7 }),
            callsign: Some("otter".to_string()),
            name: Some("worker".to_string()),
            title: "idle".to_string(),
            directory: "/repo".to_string(),
            harness: Some("claude".to_string()),
            state_since_ms: Some(1_700_000_000_000),
            rest: Some(api::PaneEpisode { number: 2, since_ms: 1_700_000_005_000 }),
            last_input_at_ms: Some(1_700_000_004_000),
            facts: Some(api::Facts {
                context_used: Some(42.5),
                context_tokens: Some(420_000),
                context_window_tokens: Some(1_000_000),
                subagents: 1,
                model: "Opus".to_string(),
                effort: "high".to_string(),
                cost_usd: Some(1.25),
                other,
            }),
            session: Some("s1".to_string()),
            hidden: false,
            quiet: true,
            display_program_status_id: Some("build/test".to_string()),
            program_status: vec![status],
            context_generation: 3,
            r#type: "conversation".to_string(),
            type_source: "builtin".to_string(),
            content: api::PaneContent::Conversation.into(),
            body: Some(api::pane::Body::Conversation(api::ConversationTarget {
                daemon: "d1".to_string(),
                group: "review".to_string(),
            })),
            ..api::Pane::default()
        };
        pane.set_state(api::PaneState::Idle);
        pane.set_state_source(api::StateSource::Hook);
        pane.set_display_state(api::DisplayState::Error);
        pane.set_display_state_source(api::StateSource::Osc7501);
        pane.set_adapter(api::Adapter::Reporting);
        pane
    }

    #[test]
    fn no_control_character_of_a_pane_type_reaches_the_terminal() {
        use api::pane_type_event::What;
        let acts = "a\u{1b}[2J\u{9b}2J";
        let event = api::TypeEvent { name: acts.into(), value: None };
        for what in [What::Event(event), What::Field(acts.into())] {
            let told = api::PaneTypeEvent { what: Some(what), ..Default::default() };
            let event = api::event::Event::PaneTypeEvent(told);
            let said = event_text(&api::Event { event: Some(event), ..Default::default() });
            assert!(!said.unwrap().contains(char::is_control));
        }
    }

    #[test]
    fn snapshot_projects_version_sources_and_all_pane_fields() {
        let mut status = api::SourceStatus {
            source: Some(api::Source { daemon: "d1".to_string(), instance: 7 }),
            ..api::SourceStatus::default()
        };
        status.set_state(api::SourceState::Current);
        let snapshot = api::Snapshot {
            epoch: 3,
            through: 12,
            topics: vec![api::Topic::Panes.into(), api::Topic::Machines.into()],
            sources: vec![status],
            panes: vec![sample_pane()],
            machine_links: vec![api::MachineLink {
                name: "devenv".to_string(),
                state: api::MachineLinkState::Unreachable.into(),
                detail: "connection lost".to_string(),
                source: Some(api::Source { daemon: "d2".to_string(), instance: 8 }),
            }],
            ..api::Snapshot::default()
        };
        let value = snapshot_json(&snapshot, api::Version { major: 0, minor: 7 });
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["api"], api::version::API.to_string());
        assert_eq!(value["daemon_api"], "0.7");
        assert_eq!(value["epoch"], 3);
        assert_eq!(value["through"], 12);
        assert_eq!(value["sources"][0]["state"], "current");
        assert_eq!(value["machine_links"][0]["name"], "devenv");
        assert_eq!(value["machine_links"][0]["state"], "unreachable");
        assert_eq!(value["machine_links"][0]["detail"], "connection lost");
        assert_eq!(value["machine_links"][0]["source"]["daemon"], "d2");
        let pane = &value["panes"][0];
        assert_eq!(pane["pane"], "p1");
        assert_eq!(pane["state"], "idle");
        assert_eq!(pane["last_state"], "unspecified");
        assert_eq!(pane["state_source"], "hook");
        assert_eq!(pane["display_state"], "error");
        assert_eq!(pane["display_state_source"], "osc7501");
        assert_eq!(pane["display_program_status_id"], "build/test");
        assert_eq!(pane["state_since_ms"], 1_700_000_000_000_u64);
        assert_eq!(pane["context_generation"], 3);
        for retired in ["since_ms", "last_input_ms", "context"] {
            assert!(pane.get(retired).is_none(), "{pane}");
        }
        assert_eq!(pane["program_status"][0]["id"], "build/test");
        assert_eq!(pane["program_status"][0]["state"], "error");
        assert_eq!(pane["program_status"][0]["kind"], "permission");
        assert_eq!(pane["program_status"][0]["progress_percent"], 50);
        assert_eq!(pane["program_status"][0]["app"], "ci");
        assert_eq!(pane["program_status"][0]["title"], "Tests");
        assert_eq!(pane["program_status"][0]["message"], "Failed");
        assert_eq!(pane["program_status"][0]["since_ms"], 1_700_000_006_000_u64);
        assert_eq!(pane["program_status"][0]["source"], "osc7501");
        assert_eq!(pane["type"], "conversation");
        assert_eq!(pane["content"], "conversation");
        assert_eq!(pane["conversation"]["daemon"], "d1");
        assert_eq!(pane["conversation"]["group"], "review");
        assert_eq!(pane["rest"], json!({"number": 2, "since_ms": 1_700_000_005_000_u64}));
        assert_eq!(pane["last_input_at_ms"], 1_700_000_004_000_u64);
        assert_eq!(pane["facts"]["context_tokens"], 420_000_u64);
        assert_eq!(pane["facts"]["context_window_tokens"], 1_000_000_u64);
        assert_eq!(pane["facts"]["other"]["branch"], "main");
    }

    #[test]
    fn pane_bodies_print_the_selected_arm_or_null() {
        use api::pane::Body;

        for (arm, body) in [
            ("terminal", Body::Terminal(api::Terminal {})),
            ("rows", Body::Rows(api::Rows {})),
            ("canvas", Body::Canvas(api::Canvas::default())),
            ("conversation", Body::Conversation(api::ConversationTarget::default())),
        ] {
            let pane = api::Pane { body: Some(body), ..api::Pane::default() };
            let json = pane_json(&pane);
            assert_eq!(json["body"], arm);
            assert!(json[arm].is_object());
            assert!(json.get("_name").is_none());
        }
        let json = pane_json(&api::Pane::default());
        assert_eq!(json.get("body"), Some(&Value::Null));
        for arm in ["terminal", "rows", "canvas", "conversation"] {
            assert!(json.get(arm).is_none());
        }
    }

    #[test]
    fn pane_episodes_print_as_records_and_absent_episodes_print_as_null() {
        let pane = api::Pane {
            pane: "p1".to_string(),
            state: api::PaneState::Done.into(),
            rest: Some(api::PaneEpisode { number: 4, since_ms: 24 }),
            wait: Some(api::PaneWait {
                number: 3,
                since_ms: 20,
                reason: "the build".to_string(),
                source: api::pane_wait::Source::Declared.into(),
                ran_out: true,
                limit_ms: Some(4),
                ..api::PaneWait::default()
            }),
            orphan: Some(api::PaneOrphan {
                parent: "p2".to_string(),
                number: 1,
                since_ms: 21,
                parent_closing: 2,
                kept: true,
                ..api::PaneOrphan::default()
            }),
            ..api::Pane::default()
        };
        let snapshot = api::Snapshot { panes: vec![pane], ..api::Snapshot::default() };
        let printed = snapshot_json(&snapshot, api::version::API);
        let row = &printed["panes"][0];
        assert_eq!(row["rest"], json!({"number": 4, "since_ms": 24}));
        assert_eq!(
            row["wait"],
            json!({
                "number": 3, "since_ms": 20, "reason": "the build", "source": "declared",
                "ends_on": null, "limit_ms": 4, "ran_out": true, "deadline_ms": null,
            })
        );
        assert_eq!(
            row["orphan"],
            json!({
                "number": 1, "since_ms": 21, "parent": "p2", "parent_label": null,
                "parent_closing": 2, "kept": true,
            })
        );
        assert!(row["block"].is_null());
        assert!(row["name"].is_null());
    }

    #[test]
    fn pane_and_source_events_project_and_unrelated_events_are_skipped() {
        let source = Some(api::Source { daemon: "d1".to_string(), instance: 7 });
        let changed = api::Event {
            epoch: 1,
            number: 4,
            source: source.clone(),
            event: Some(api::event::Event::PaneChanged(api::PaneChanged {
                pane: Some(Box::new(sample_pane())),
            })),
            ..api::Event::default()
        };
        let value = event_json(&changed).unwrap();
        assert_eq!(value["type"], "pane_changed");
        assert_eq!(value["number"], 4);
        assert_eq!(value["source"]["daemon"], "d1");
        assert_eq!(value["pane"]["callsign"], "otter");

        let closed = api::Event {
            epoch: 1,
            number: 5,
            source: source.clone(),
            event: Some(api::event::Event::PaneClosed(api::PaneClosed {
                pane: "p1".to_string(),
                reopenable: None,
                ..api::PaneClosed::default()
            })),
            ..api::Event::default()
        };
        let value = event_json(&closed).unwrap();
        assert_eq!(value["type"], "pane_closed");
        assert_eq!(value["pane"], "p1");

        let removed = api::Event {
            epoch: 1,
            number: 6,
            source: source.clone(),
            event: Some(api::event::Event::MachineRemoved(api::MachineRemoved {
                source: Some(api::Source { daemon: "d2".to_string(), instance: 9 }),
            })),
            ..api::Event::default()
        };
        let value = event_json(&removed).unwrap();
        assert_eq!(value["type"], "machine_removed");
        assert_eq!(value["removed_source"]["daemon"], "d2");

        let unrelated = api::Event {
            epoch: 1,
            number: 7,
            source,
            event: Some(api::event::Event::Presence(api::Presence::default())),
            ..api::Event::default()
        };
        assert!(event_json(&unrelated).is_none());
    }

    #[test]
    fn machine_link_changed_prints_in_json_and_text() {
        let source = Some(api::Source { daemon: "d1".to_string(), instance: 7 });
        let linked = Some(api::Source { daemon: "d2".to_string(), instance: 8 });
        let unreachable = api::Event {
            epoch: 1,
            number: 8,
            source: source.clone(),
            event: Some(api::event::Event::MachineLinkChanged(api::MachineLinkChanged {
                link: Some(api::MachineLink {
                    name: "devenv".to_string(),
                    state: api::MachineLinkState::Unreachable.into(),
                    detail: "connection lost".to_string(),
                    source: linked.clone(),
                }),
                removed: false,
            })),
            ..api::Event::default()
        };
        let value = event_json(&unreachable).unwrap();
        assert_eq!(value["type"], "machine_link_changed");
        assert_eq!(value["machine_link"]["link"]["name"], "devenv");
        assert_eq!(value["machine_link"]["link"]["state"], "unreachable");
        assert_eq!(value["machine_link"]["link"]["detail"], "connection lost");
        assert_eq!(value["machine_link"]["link"]["source"]["daemon"], "d2");
        assert_eq!(value["machine_link"]["removed"], false);
        assert_eq!(
            event_text(&unreachable).as_deref(),
            Some("8  machine_link_changed  devenv  unreachable  connection lost")
        );

        let connected = api::Event {
            epoch: 1,
            number: 9,
            source: source.clone(),
            event: Some(api::event::Event::MachineLinkChanged(api::MachineLinkChanged {
                link: Some(api::MachineLink {
                    name: "devenv".to_string(),
                    state: api::MachineLinkState::Connected.into(),
                    detail: String::new(),
                    source: linked,
                }),
                removed: false,
            })),
            ..api::Event::default()
        };
        assert_eq!(
            event_text(&connected).as_deref(),
            Some("9  machine_link_changed  devenv  connected")
        );

        let removed = api::Event {
            epoch: 1,
            number: 10,
            source,
            event: Some(api::event::Event::MachineLinkChanged(api::MachineLinkChanged {
                link: Some(api::MachineLink { name: "devenv".to_string(), ..Default::default() }),
                removed: true,
            })),
            ..api::Event::default()
        };
        assert_eq!(
            event_text(&removed).as_deref(),
            Some("10  machine_link_changed  devenv  removed")
        );
    }

    #[test]
    fn ended_marks_fell_behind_and_replaced_as_resubscribe() {
        let mut fell = api::Ended {
            epoch: 2,
            reached: 99,
            detail: "budget exceeded".to_string(),
            ..api::Ended::default()
        };
        fell.set_reason(api::ended::Reason::FellBehind);
        let value = ended_json(&fell);
        assert_eq!(value["type"], "ended");
        assert_eq!(value["reason"], "fell_behind");
        assert_eq!(value["reached"], 99);
        assert_eq!(value["resubscribe"], true);

        let mut stopping = api::Ended { epoch: 2, reached: 100, ..api::Ended::default() };
        stopping.set_reason(api::ended::Reason::Stopping);
        let value = ended_json(&stopping);
        assert_eq!(value["reason"], "stopping");
        assert_eq!(value["resubscribe"], false);
    }
}
