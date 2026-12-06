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
use std::sync::OnceLock;
use std::time::Duration;

use muster_api as api;
use muster_api::connection::{self, HandshakeError};
use prost_reflect::{
    DescriptorPool, DynamicMessage, EnumDescriptor, Kind, MapKey, ReflectMessage as _,
    Value as ReflectValue,
};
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

    let mut topics = vec![api::Topic::Panes.into()];
    if json_mode
        && welcome
            .machine
            .as_ref()
            .and_then(|machine| machine.features.as_ref())
            .is_some_and(|features| features.topics.contains(&api::Topic::Plugins.into()))
    {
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
    let mut document = json!({
        "type": "snapshot",
        "api": api::version::API.to_string(),
        "daemon_api": daemon_api.to_string(),
        "epoch": snapshot.epoch,
        "through": snapshot.through,
        "sources": snapshot.sources.iter().map(source_status_json).collect::<Vec<_>>(),
        "panes": snapshot.panes.iter().map(pane_json).collect::<Vec<_>>(),
    });
    if snapshot.topics.contains(&api::Topic::Plugins.into()) {
        document["plugin_records"] = json!(
            snapshot
                .plugin_records
                .iter()
                .map(|record| message_json("muster.api.PluginRecord", record))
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
        api::event::Event::PluginRecordSet(record) => Some(json!({
            "type": "plugin_record_set",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "record": message_json("muster.api.PluginRecord", record),
        })),
        api::event::Event::PluginRecordRemoved(record) => Some(json!({
            "type": "plugin_record_removed",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "record": message_json("muster.api.PluginRecordRemoved", record),
        })),
        api::event::Event::PluginEvent(publication) => Some(json!({
            "type": "plugin_event",
            "epoch": event.epoch,
            "number": event.number,
            "source": source,
            "event": message_json("muster.api.PluginEvent", publication),
        })),
        // Other topics are not subscribed here; unknown future arms are skipped per API contract.
        _ => None,
    }
}

pub(crate) fn ended_json(ended: &api::Ended) -> Value {
    let Value::Object(mut map) = message_json("muster.api.Ended", ended) else {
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
    pane.callsign.as_deref().unwrap_or(&pane.pane)
}

fn descriptor_pool() -> &'static DescriptorPool {
    // Built lazily so plain `muster` invocations pay nothing when `muster events --json` is unused.
    static POOL: OnceLock<DescriptorPool> = OnceLock::new();
    POOL.get_or_init(|| {
        DescriptorPool::decode(api::DESCRIPTOR_SET)
            .expect("muster_api::DESCRIPTOR_SET decodes into a DescriptorPool")
    })
}

fn message_json<M: prost::Message>(full_name: &str, message: &M) -> Value {
    let descriptor = descriptor_pool()
        .get_message_by_name(full_name)
        .unwrap_or_else(|| panic!("muster_api schema declares no {full_name}"));
    let bytes = message.encode_to_vec();
    let dynamic = DynamicMessage::decode(descriptor, bytes.as_slice()).unwrap_or_else(|error| {
        panic!("{full_name} failed to decode into DynamicMessage: {error}")
    });
    dynamic_message_json(&dynamic)
}

fn dynamic_message_json(message: &DynamicMessage) -> Value {
    let descriptor = message.descriptor();
    let mut map = serde_json::Map::new();
    for field in descriptor.fields() {
        if field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic())
            && !message.has_field(&field)
        {
            continue;
        }
        let value = if field.supports_presence() && !message.has_field(&field) {
            Value::Null
        } else {
            reflect_value_json(&field.kind(), message.get_field(&field).as_ref())
        };
        map.insert(field.name().to_string(), value);
    }
    Value::Object(map)
}

fn reflect_value_json(kind: &Kind, value: &ReflectValue) -> Value {
    match value {
        ReflectValue::Bool(flag) => Value::Bool(*flag),
        ReflectValue::I32(number) => json!(*number),
        ReflectValue::I64(number) => json!(*number),
        ReflectValue::U32(number) => json!(*number),
        ReflectValue::U64(number) => json!(*number),
        ReflectValue::F32(number) => serde_json::to_value(number).unwrap_or(Value::Null),
        ReflectValue::F64(number) => serde_json::to_value(number).unwrap_or(Value::Null),
        ReflectValue::String(text) => Value::String(text.clone()),
        ReflectValue::Bytes(bytes) => Value::String(encode_base64(bytes)),
        ReflectValue::EnumNumber(number) => match kind {
            Kind::Enum(enum_desc) => enum_value_json(enum_desc, *number),
            _ => json!(*number),
        },
        ReflectValue::Message(nested) => dynamic_message_json(nested),
        ReflectValue::List(items) => {
            Value::Array(items.iter().map(|item| reflect_value_json(kind, item)).collect())
        }
        ReflectValue::Map(entries) => {
            let value_kind = match kind {
                Kind::Message(entry) => entry.map_entry_value_field().kind(),
                other => other.clone(),
            };
            let ordered: BTreeMap<String, Value> = entries
                .iter()
                .map(|(key, entry)| {
                    (map_key_to_string(key), reflect_value_json(&value_kind, entry))
                })
                .collect();
            Value::Object(ordered.into_iter().collect())
        }
    }
}

fn map_key_to_string(key: &MapKey) -> String {
    match key {
        MapKey::Bool(flag) => flag.to_string(),
        MapKey::I32(number) => number.to_string(),
        MapKey::I64(number) => number.to_string(),
        MapKey::U32(number) => number.to_string(),
        MapKey::U64(number) => number.to_string(),
        MapKey::String(text) => text.clone(),
    }
}

fn enum_prefix(enum_name: &str) -> String {
    let mut prefix = String::with_capacity(enum_name.len() + 4);
    for (index, ch) in enum_name.chars().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            prefix.push('_');
        }
        prefix.push(ch.to_ascii_uppercase());
    }
    prefix.push('_');
    prefix
}

fn enum_value_json(enum_desc: &EnumDescriptor, number: i32) -> Value {
    let Some(value) = enum_desc.get_value(number) else {
        return json!(number);
    };
    let prefix = enum_prefix(enum_desc.name());
    let stripped = value.name().strip_prefix(&prefix).unwrap_or(value.name());
    Value::String(stripped.to_ascii_lowercase())
}

fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { ALPHABET[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

fn source_json(source: &api::Source) -> Value {
    message_json("muster.api.Source", source)
}

fn source_status_json(status: &api::SourceStatus) -> Value {
    message_json("muster.api.SourceStatus", status)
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

fn pane_json(pane: &api::Pane) -> Value {
    message_json("muster.api.Pane", pane)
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
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use prost_reflect::MessageDescriptor;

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
            body: Some(api::pane::Body::Conversation(api::ConversationTarget {
                daemon_id: "d1".to_string(),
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
        assert_eq!(pane["conversation"]["daemon_id"], "d1");
        assert_eq!(pane["conversation"]["group"], "review");
        assert_eq!(pane["rest"], json!({"number": 2, "since_ms": 1_700_000_005_000_u64}));
        assert_eq!(pane["last_input_at_ms"], 1_700_000_004_000_u64);
        assert_eq!(pane["facts"]["context_tokens"], 420_000_u64);
        assert_eq!(pane["facts"]["other"]["branch"], "main");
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
                maker: "p2".to_string(),
                number: 1,
                since_ms: 21,
                maker_closing: 2,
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
                "ends_on": null, "limit_ms": 4, "ran_out": true,
            })
        );
        assert_eq!(
            row["orphan"],
            json!({
                "number": 1, "since_ms": 21, "maker": "p2", "maker_label": null,
                "maker_closing": 2, "kept": true,
            })
        );
        assert!(row["block"].is_null());
        assert!(row["name"].is_null());
    }

    fn populate_message(descriptor: &MessageDescriptor) -> DynamicMessage {
        let mut msg = DynamicMessage::new(descriptor.clone());
        for field in descriptor.fields() {
            if field.is_map() {
                let Kind::Message(entry) = field.kind() else { unreachable!() };
                let value = sample_reflect_value(&entry.map_entry_value_field().kind());
                let mut map = HashMap::new();
                map.insert(MapKey::String("k".to_string()), value);
                msg.set_field(&field, ReflectValue::Map(map));
            } else if field.is_list() {
                msg.set_field(
                    &field,
                    ReflectValue::List(vec![sample_reflect_value(&field.kind())]),
                );
            } else {
                msg.set_field(&field, sample_reflect_value(&field.kind()));
            }
        }
        msg
    }

    fn sample_reflect_value(kind: &Kind) -> ReflectValue {
        match kind {
            Kind::Bool => ReflectValue::Bool(true),
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => ReflectValue::I32(1),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => ReflectValue::I64(2),
            Kind::Uint32 | Kind::Fixed32 => ReflectValue::U32(3),
            Kind::Uint64 | Kind::Fixed64 => ReflectValue::U64(4),
            Kind::Float => ReflectValue::F32(1.5),
            Kind::Double => ReflectValue::F64(2.5),
            Kind::String => ReflectValue::String("sample".to_string()),
            Kind::Bytes => ReflectValue::Bytes(prost::bytes::Bytes::from_static(b"hi")),
            Kind::Enum(enum_desc) => {
                let value = enum_desc.values().nth(1).unwrap_or_else(|| enum_desc.default_value());
                ReflectValue::EnumNumber(value.number())
            }
            Kind::Message(nested) => ReflectValue::Message(populate_message(nested)),
        }
    }

    fn assert_all_descriptor_fields_present(
        descriptor: &MessageDescriptor,
        value: &Value,
        seen_enums: &mut BTreeSet<String>,
    ) {
        let object = value
            .as_object()
            .unwrap_or_else(|| panic!("{} did not serialize to an object", descriptor.full_name()));
        for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
            let present = oneof.fields().filter(|arm| object.contains_key(arm.name())).count();
            assert_eq!(present, 1, "{} must project exactly one arm", oneof.full_name());
        }
        for field in descriptor.fields() {
            let name = field.name();
            let in_real_oneof = field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic());
            if in_real_oneof && !object.contains_key(name) {
                continue;
            }
            let projected = object.get(name).unwrap_or_else(|| {
                panic!("missing field {}.{name} in JSON projection", descriptor.full_name())
            });
            match field.kind() {
                Kind::Message(nested) if field.is_map() => {
                    assert!(
                        projected.is_object(),
                        "{}.{name} must be an object",
                        descriptor.full_name()
                    );
                    let value_kind = nested.map_entry_value_field().kind();
                    if let Kind::Enum(enum_desc) = value_kind {
                        check_enum_prefixes(&enum_desc, seen_enums);
                    }
                }
                Kind::Message(nested) if field.is_list() => {
                    let first =
                        projected.as_array().and_then(|items| items.first()).unwrap_or_else(|| {
                            panic!("{}.{name} must be a non-empty list", descriptor.full_name())
                        });
                    assert_all_descriptor_fields_present(&nested, first, seen_enums);
                }
                Kind::Message(nested) => {
                    assert_all_descriptor_fields_present(&nested, projected, seen_enums);
                }
                Kind::Enum(enum_desc) => {
                    check_enum_prefixes(&enum_desc, seen_enums);
                }
                _ => {}
            }
        }
    }

    fn check_enum_prefixes(enum_desc: &EnumDescriptor, seen: &mut BTreeSet<String>) {
        if !seen.insert(enum_desc.full_name().to_string()) {
            return;
        }
        let prefix = enum_prefix(enum_desc.name());
        for value in enum_desc.values() {
            assert!(
                value.name().starts_with(&prefix),
                "enum value {}.{} does not start with expected prefix {prefix:?}",
                enum_desc.full_name(),
                value.name()
            );
            let json = enum_value_json(enum_desc, value.number());
            let text = json.as_str().expect("known enum value projects to string");
            assert!(!text.is_empty(), "empty stripped enum name for {}", value.name());
        }
    }

    #[test]
    fn schema_projection_covers_every_pane_source_and_ended_field_and_enum() {
        let pool = descriptor_pool();
        let mut seen_enums = BTreeSet::new();
        for name in
            ["muster.api.Pane", "muster.api.SourceStatus", "muster.api.Source", "muster.api.Ended"]
        {
            let descriptor = pool.get_message_by_name(name).expect("descriptor exists");
            let populated = populate_message(&descriptor);
            let projected = dynamic_message_json(&populated);
            assert_all_descriptor_fields_present(&descriptor, &projected, &mut seen_enums);
            // A oneof keeps only the arm set last, so each arm gets a pass of its own.
            for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
                for arm in oneof.fields() {
                    let mut populated = populate_message(&descriptor);
                    populated.set_field(&arm, sample_reflect_value(&arm.kind()));
                    let projected = dynamic_message_json(&populated);
                    assert!(
                        projected.get(arm.name()).is_some(),
                        "{} is not projected",
                        arm.full_name()
                    );
                    assert_all_descriptor_fields_present(&descriptor, &projected, &mut seen_enums);
                }
            }
        }
        assert!(seen_enums.contains("muster.api.PaneState"));
        assert!(seen_enums.contains("muster.api.StateSource"));
        assert!(seen_enums.contains("muster.api.ProgramStatus.Kind"));
        assert!(seen_enums.contains("muster.api.Ended.Reason"));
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
