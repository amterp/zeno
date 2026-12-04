//! `muster events`: stream the daemon API's pane updates as NDJSON (or one-line human summaries).
//!
//! A thin client of `api.subscribe` (`proto/muster_api.proto`). Connects straight to this
//! machine's daemon socket, subscribes to `TOPIC_PANES`, prints the snapshot first, and then
//! prints each update as the daemon sends it until stopped or ended.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use muster_api as api;
use muster_api::connection::{self, HandshakeError};
use serde_json::{Value, json};

use crate::{Trouble, daemon};

/// Bounded wait for handshake and the initial subscribe snapshot so a wedged daemon fails fast.
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to this machine's daemon, subscribes to `TOPIC_PANES`, and streams the snapshot and
/// subsequent events to `out`.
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

    let subscribe = api::Request {
        correlation: "1".to_string(),
        request: Some(api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Subscribe(api::Subscribe {
                topics: vec![api::Topic::Panes.into()],
            })),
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
            Some(api::daemon_message::Message::Answer(_)) | None => {}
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

fn connect(socket: &Path) -> Result<(UnixStream, api::Welcome), Trouble> {
    let mut stream = UnixStream::connect(socket).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => Trouble::Unreachable(crate::dial::not_permitted(
            &format!("the muster-daemon at {}", socket.display()),
            &error,
        )),
        _ => Trouble::Unreachable(format!(
            "no muster-daemon answered at {} ({error}). One runs while Muster does; set ${} to \
             reach another.",
            socket.display(),
            daemon::SOCKET,
        )),
    })?;
    let _ = stream.set_read_timeout(Some(SETUP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SETUP_TIMEOUT));
    let client =
        api::Client { name: "muster-cli".to_string(), version: env!("CARGO_PKG_VERSION").into() };
    let welcome = connection::open(&mut stream, client).map_err(|error| match error {
        HandshakeError::Refused(refused) => Trouble::Refused(format!(
            "the muster-daemon at {} refused the API handshake: {}",
            socket.display(),
            refused.reason
        )),
        HandshakeError::Unreadable(why) => Trouble::Refused(why),
        HandshakeError::Unreachable(why) | HandshakeError::Garbled(why) => Trouble::Unreachable(
            format!("no muster-daemon answered the API handshake at {} ({why}).", socket.display()),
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
                    "the muster-daemon at {} hung up before answering api.subscribe.",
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
                        "the muster-daemon refused api.subscribe: {why}"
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
            Some(api::daemon_message::Message::Event(_)) | None => {}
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
             dropped; run `muster events` again and reconcile from its new snapshot.",
            ended.reached, ended.epoch
        ),
        api::ended::Reason::Replaced => format!(
            "event stream ended: a newer daemon took over at event {} (epoch {}){detail}. Run \
             `muster events` again to follow the new daemon.",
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
    json!({
        "type": "snapshot",
        "api": api::version::API.to_string(),
        "daemon_api": daemon_api.to_string(),
        "epoch": snapshot.epoch,
        "through": snapshot.through,
        "sources": snapshot.sources.iter().map(source_status_json).collect::<Vec<_>>(),
        "panes": snapshot.panes.iter().map(pane_json).collect::<Vec<_>>(),
    })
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
        })),
        api::event::Event::SourceChanged(changed) => Some(json!({
            "type": "source_changed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "status": changed.status.as_ref().map(source_status_json),
        })),
        api::event::Event::MachineRemoved(removed) => Some(json!({
            "type": "machine_removed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "removed_source": removed.source.as_ref().map(source_json),
        })),
        // Other topics are not subscribed here; unknown future arms are skipped per API contract.
        _ => None,
    }
}

pub(crate) fn ended_json(ended: &api::Ended) -> Value {
    json!({
        "type": "ended",
        "reason": ended_reason(ended.reason()),
        "epoch": ended.epoch,
        "reached": ended.reached,
        "detail": ended.detail,
        "resubscribe": should_resubscribe(ended.reason()),
    })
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
        api::event::Event::SourceChanged(changed) => {
            let status = changed.status.as_ref()?;
            let daemon = status.source.as_ref().map_or("", |source| source.daemon.as_str());
            Some(format!(
                "{}  source_changed  {daemon}  {}",
                event.number,
                source_state(status.state()),
            ))
        }
        api::event::Event::MachineRemoved(removed) => {
            let daemon = removed.source.as_ref().map_or("", |source| source.daemon.as_str());
            Some(format!("{}  machine_removed  {daemon}", event.number))
        }
        _ => None,
    }
}

fn pane_label(pane: &api::Pane) -> &str {
    if pane.callsign.is_empty() { &pane.pane } else { &pane.callsign }
}

fn source_json(source: &api::Source) -> Value {
    json!({
        "daemon": source.daemon,
        "instance": source.instance,
    })
}

fn source_status_json(status: &api::SourceStatus) -> Value {
    json!({
        "source": status.source.as_ref().map(source_json),
        "state": source_state(status.state()),
        "unreachable_since_ms": status.unreachable_since_ms,
    })
}

fn source_state(state: api::SourceState) -> &'static str {
    match state {
        api::SourceState::Unspecified => "unspecified",
        api::SourceState::Current => "current",
        api::SourceState::Restoring => "restoring",
        api::SourceState::CatchingUp => "catching_up",
        api::SourceState::Unreachable => "unreachable",
    }
}

fn pane_json(pane: &api::Pane) -> Value {
    let last_state = match pane.last_state() {
        api::PaneState::Unspecified => Value::Null,
        other => json!(pane_state(other)),
    };
    json!({
        "pane": pane.pane,
        "source": pane.source.as_ref().map(source_json),
        "callsign": pane.callsign,
        "name": pane.name,
        "title": pane.title,
        "directory": pane.directory,
        "harness": pane.harness,
        "state": pane_state(pane.state()),
        "last_state": last_state,
        "since_ms": pane.since_ms,
        "idle_since_ms": pane.idle_since_ms,
        "last_input_ms": pane.last_input_ms,
        "facts": pane.facts.as_ref().map(facts_json),
        "unread_input": pane.unread_input.as_ref().map(unread_input_json),
        "session": pane.session,
        "maker": pane.maker,
        "hidden": pane.hidden,
        "quiet": pane.quiet,
        "adapter": adapter(pane.adapter()),
        "context_change": pane.context_change.as_ref().map(context_change_json),
        "name_from_session": pane.name_from_session,
        "canvas": pane.canvas.as_ref().map(canvas_json),
        "conversation": pane.conversation.as_ref().map(|target| json!({
            "daemon": target.daemon_id, "group": target.group,
        })),
        "session_transcript": pane.session_transcript.as_ref().map(transcript_json),
    })
}

fn facts_json(facts: &api::Facts) -> Value {
    let other: BTreeMap<&String, &String> = facts.other.iter().collect();
    json!({
        "context_used": facts.context_used,
        "context_tokens": facts.context_tokens,
        "subagents": facts.subagents,
        "model": facts.model,
        "effort": facts.effort,
        "cost_usd": facts.cost_usd,
        "waiting": facts.waiting,
        "other": other,
    })
}

fn unread_input_json(unread: &api::UnreadInput) -> Value {
    json!({
        "bytes": unread.bytes,
        "since_ms": unread.since_ms,
        "program": unread.program,
        "pid": unread.pid,
    })
}

fn context_change_json(change: &api::ContextChange) -> Value {
    let kind = match change.kind() {
        api::ContextChangeKind::Unspecified => "unspecified",
        api::ContextChangeKind::Cleared => "cleared",
        api::ContextChangeKind::Compacted => "compacted",
    };
    json!({
        "kind": kind,
        "at_ms": change.at_ms,
    })
}

fn canvas_json(canvas: &api::Canvas) -> Value {
    let kind = match canvas.kind() {
        api::CanvasKind::Unspecified => "unspecified",
        api::CanvasKind::Markdown => "markdown",
        api::CanvasKind::Html => "html",
        api::CanvasKind::Image => "image",
    };
    json!({
        "revision": canvas.revision,
        "kind": kind,
        "title": canvas.title,
        "bytes": canvas.bytes,
        "opened_by": canvas.opened_by,
    })
}

fn transcript_json(transcript: &api::SessionTranscript) -> Value {
    json!({
        "session_id": transcript.session_id,
        "path": transcript.path,
        "directory": transcript.directory,
    })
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
        api::PaneState::Error => "error",
    }
}

fn adapter(adapter: api::Adapter) -> &'static str {
    match adapter {
        api::Adapter::Unspecified => "unspecified",
        api::Adapter::Unsaid => "unsaid",
        api::Adapter::Reporting => "reporting",
        api::Adapter::Silent => "silent",
        api::Adapter::None => "none",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn sample_pane() -> api::Pane {
        let mut other = HashMap::new();
        other.insert("branch".to_string(), "main".to_string());
        let mut pane = api::Pane {
            pane: "p1".to_string(),
            source: Some(api::Source { daemon: "d1".to_string(), instance: 7 }),
            callsign: "otter".to_string(),
            name: "worker".to_string(),
            title: "idle".to_string(),
            directory: "/repo".to_string(),
            harness: "claude".to_string(),
            since_ms: Some(1_700_000_000_000),
            idle_since_ms: Some(1_700_000_005_000),
            last_input_ms: Some(1_700_000_004_000),
            facts: Some(api::Facts {
                context_used: Some(42.5),
                context_tokens: Some(420_000),
                subagents: 1,
                model: "Opus".to_string(),
                effort: "high".to_string(),
                cost_usd: Some(1.25),
                waiting: String::new(),
                other,
            }),
            session: "s1".to_string(),
            hidden: false,
            quiet: true,
            ..api::Pane::default()
        };
        pane.set_state(api::PaneState::Idle);
        pane.set_adapter(api::Adapter::Reporting);
        pane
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
            sources: vec![status],
            panes: vec![sample_pane()],
            ..api::Snapshot::default()
        };
        let value = snapshot_json(&snapshot, api::Version { major: 0, minor: 7 });
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["api"], api::version::API.to_string());
        assert_eq!(value["daemon_api"], "0.7");
        assert_eq!(value["epoch"], 3);
        assert_eq!(value["through"], 12);
        assert_eq!(value["sources"][0]["state"], "current");
        assert_eq!(value["panes"][0]["pane"], "p1");
        assert_eq!(value["panes"][0]["state"], "idle");
        assert!(value["panes"][0]["last_state"].is_null());
        assert_eq!(value["panes"][0]["idle_since_ms"], 1_700_000_005_000_u64);
        assert_eq!(value["panes"][0]["last_input_ms"], 1_700_000_004_000_u64);
        assert_eq!(value["panes"][0]["facts"]["context_tokens"], 420_000_u64);
        assert_eq!(value["panes"][0]["facts"]["other"]["branch"], "main");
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
            event: Some(api::event::Event::PaneClosed(api::PaneClosed { pane: "p1".to_string() })),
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
