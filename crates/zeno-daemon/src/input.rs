//! An input connection: keystrokes, clicks, pastes and `pane send` text.
//!
//! Each event names its pane and goes to that pane's writer queue, which encodes it against
//! the pane's modes (`writer.rs`). The connection never waits on a pane: an event for a pane
//! whose program has stopped reading, with its queue full, is dropped rather than held, since
//! holding it would stall every other pane's input behind one program.

use std::collections::HashMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::input::{Chord, KeyAction, Modifiers, OptionAsAlt};
use zeno_daemon_proto::connection;
use zeno_daemon_proto::{self as proto, input_event, input_event::perform};
use zeno_vt::{MouseAction, MouseButton, MouseEvent};

use crate::pane::{OnGrid, PaneIo, WeakOnGrid};
use crate::pane_view::{Dropped, View};
use crate::pty;
use crate::rows_input::{self, Sent};
use crate::session::{HANDING_OVER, Reply, Shared};
use crate::writer::{Input, OwnedKey, Wheel};

/// The input connections that clients hold open.
#[derive(Debug, Default)]
pub(crate) struct Connections {
    open: Mutex<Open>,
    ended: Condvar,
}

#[derive(Debug, Default)]
struct Open {
    next: u64,
    streams: HashMap<u64, UnixStream>,
}

/// One of [`Connections`], for as long as it is served.
struct Served<'a> {
    connections: &'a Connections,
    number: u64,
}

impl Connections {
    /// Nothing when the process is out of descriptors: the connection is served, and not waited
    /// for.
    fn serve(&self, stream: &UnixStream) -> Option<Served<'_>> {
        let stream = stream.try_clone().ok()?;
        let mut open = poison::lock(&self.open, "daemon.inputs");
        let number = open.next;
        open.next += 1;
        open.streams.insert(number, stream);
        Some(Served { connections: self, number })
    }

    /// Ends this daemon's side of every connection, by which a client knows to take its input
    /// elsewhere. What it sent until then is still read.
    pub(crate) fn hang_up(&self) {
        for stream in poison::lock(&self.open, "daemon.inputs").streams.values() {
            let _ = stream.shutdown(Shutdown::Write);
        }
    }

    /// Waits until every client has hung up and all that it sent is read.
    pub(crate) fn wait_until_ended(&self, within: Duration) {
        let open = poison::lock(&self.open, "daemon.inputs");
        let waited = self.ended.wait_timeout_while(open, within, |open| !open.streams.is_empty());
        drop(waited);
    }
}

impl Drop for Served<'_> {
    fn drop(&mut self) {
        poison::lock(&self.connections.open, "daemon.inputs").streams.remove(&self.number);
        self.connections.ended.notify_all();
    }
}

/// Serves a welcomed input connection until it hangs up.
pub(crate) fn serve(mut stream: UnixStream, shared: &Arc<Shared>, client: &str) {
    log::info("daemon.input.opened", fields! { "client" => client });
    let _served = shared.inputs.serve(&stream);
    crate::priority::interactive();
    let mut panes = Panes::default();
    let mut receipts = None;
    // Panes whose queue was full at the last event, so a stall is said once rather than per
    // keystroke.
    let mut stalled: Vec<String> = Vec::new();
    loop {
        let event = match connection::receive::<proto::InputEvent>(&mut stream) {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(error) => {
                log::warn(
                    "daemon.input.unreadable",
                    fields! {
                        "client" => client,
                        "error" => error,
                        "impact" => "the input connection is closed; its client has to reconnect",
                        "check" => "whether the client speaks this daemon's protocol version",
                    },
                );
                break;
            }
        };
        if let Some(input_event::Input::AnsweredSend(asked)) = event.input {
            // Close a connection that cannot answer so the follower can replace it.
            let Some(sender) = receipts.get_or_insert_with(|| input_answers(&stream)) else {
                break;
            };
            let sent = match &asked.send {
                Some(send) => queue_send(shared, &event.pane, send, asked.check_canonical),
                None => Err(Reply::unsupported()),
            };
            answer_send(event.pane, asked.request_id, sent, sender);
            continue;
        }
        let Some(asked) = event.input else { continue };
        let is_type_key = matches!(asked, input_event::Input::TypeKey(_));
        let shown = match panes.get(&event.pane, || shared.lock().on_grid(&event.pane)) {
            Ok(shown) => shown,
            Err(refused) if refused.outcome == proto::Outcome::NotThere => {
                log::debug("daemon.input.no_pane", fields! { "pane" => event.pane });
                continue;
            }
            Err(refused) => {
                let page = shared.lock().type_of_page(&event.pane).filter(|_| is_type_key);
                match page {
                    Some(view) => to_type(&event.pane, &view, asked),
                    None => log::debug(
                        "daemon.input.refused",
                        fields! { "pane" => event.pane, "why" => refused.reason },
                    ),
                }
                continue;
            }
        };
        let io = match (&shown, &asked) {
            (OnGrid::Rows { view, .. }, _) => {
                to_type(&event.pane, view, asked);
                continue;
            }
            // It never reaches the program, even with no code to take it.
            (OnGrid::Program(io), input_event::Input::TypeKey(_)) => {
                match io.view() {
                    Some(view) => to_type(&event.pane, view, asked),
                    None => type_input_dropped(&event.pane, Dropped::NotRunning),
                }
                continue;
            }
            (OnGrid::Program(io), _) => io,
        };
        let Some(input) = input_of(asked) else { continue };
        // The app takes a receipt as the promise of a paint, and warns when none follows.
        let receipt = if let Some(sent_at_ns) = event.sent_at_ns
            && input.should_paint()
        {
            let sender = receipts.get_or_insert_with(|| input_answers(&stream));
            sender.as_ref().map(|sender| Receipt { sender: Arc::downgrade(sender), sent_at_ns })
        } else {
            None
        };
        if queue_direct(shared, &event.pane, io, input, receipt) {
            stalled.retain(|pane| *pane != event.pane);
        } else if io.input_held_for_handoff() {
            log::debug(
                "daemon.input.refused",
                fields! { "pane" => event.pane, "why" => HANDING_OVER },
            );
        } else if io.discards().is_restarting() {
            log::debug("daemon.input.restarting", fields! { "pane" => event.pane });
        } else if !stalled.contains(&event.pane) {
            log::warn(
                "daemon.input.dropped",
                fields! {
                    "pane" => event.pane,
                    "impact" => "input for this pane is dropped until its program reads again",
                    "check" => "whether the pane's program has stopped reading its terminal",
                },
            );
            stalled.push(event.pane);
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
    log::info("daemon.input.closed", fields! { "client" => client });
}

fn to_type(pane: &str, view: &View, input: input_event::Input) {
    if let Err(why) = view.input(input, None) {
        type_input_dropped(pane, why);
    }
}

fn type_input_dropped(pane: &str, why: Dropped) {
    let why = match why {
        Dropped::NotRunning => "the pane's type is not running",
        Dropped::Broken => "the pane's type is broken",
        Dropped::Behind => "more input than is kept waits for the pane's type",
    };
    log::debug("daemon.input.type_input_dropped", fields! { "pane" => pane, "why" => why });
}

/// Answers a send, once the type's code has come to one that a pane of rows was sent. That is
/// waited for on a thread of its own, since other panes' input comes over the same connection.
fn answer_send(
    pane: String,
    request_id: u64,
    sent: Result<Queued, Reply>,
    sender: &Arc<SyncSender<proto::InputWritten>>,
) {
    let sender = Arc::clone(sender);
    let answer = move |reply: Reply| {
        let _ = sender.try_send(proto::InputWritten {
            pane,
            send_answer: Some(proto::Answer {
                id: request_id,
                outcome: reply.outcome.into(),
                reason: reply.reason,
                ..Default::default()
            }),
            ..Default::default()
        });
    };
    match sent {
        Err(refused) => answer(refused),
        Ok(Queued::ToProgram) => answer(Reply::done()),
        Ok(Queued::ToType(sent)) => {
            let wait = move || answer(sent.reply());
            let waiting = std::thread::Builder::new().name("zeno-daemon-type-send".into());
            if let Err(error) = waiting.spawn(wait) {
                log::warn(
                    "daemon.input.send_unanswered",
                    fields! {
                        "error" => error,
                        "impact" => "a `pane send` was queued, and its caller is told only that \
                                     no answer came",
                        "solution" => "the daemon could not start a thread; check its thread and \
                                       memory limits",
                    },
                );
            }
        }
    }
}

fn input_answers(stream: &UnixStream) -> Option<Arc<SyncSender<proto::InputWritten>>> {
    match open_receipts(stream) {
        Ok(sender) => Some(sender),
        Err(error) => {
            log::warn(
                "daemon.input.receipts_failed",
                fields! {
                    "error" => error,
                    "impact" => "the app cannot receive input receipts or send answers",
                },
            );
            None
        }
    }
}

fn open_receipts(stream: &UnixStream) -> std::io::Result<Arc<SyncSender<proto::InputWritten>>> {
    let mut stream = stream.try_clone()?;
    let (send, receive) = mpsc::sync_channel(1024);
    std::thread::Builder::new().name("zeno-daemon-input-receipts".into()).spawn(move || {
        for written in receive {
            if connection::send(&mut stream, &written).is_err() {
                // Not the other side, which would drop what the client has sent already.
                let _ = stream.shutdown(Shutdown::Write);
                break;
            }
        }
    })?;
    Ok(Arc::new(send))
}

#[derive(Debug)]
pub(crate) struct Receipt {
    // A blocked pane's queued keystrokes must not keep a closed client's socket alive.
    sender: Weak<SyncSender<proto::InputWritten>>,
    sent_at_ns: u64,
}

impl Receipt {
    pub(crate) fn written(self, pane: &str) {
        if let Some(sender) = self.sender.upgrade() {
            let _ = sender.try_send(proto::InputWritten {
                pane: pane.to_string(),
                sent_at_ns: self.sent_at_ns,
                send_answer: None,
            });
        }
    }
}

/// The panes a connection has sent input to, by name, so that a keystroke does not take the
/// session lock. Held weakly: a connection keeps no pane alive.
#[derive(Default)]
struct Panes {
    cached: HashMap<String, WeakOnGrid>,
}

impl Panes {
    /// The pane named `name`, from the cache, else from `look_up`.
    fn get(
        &mut self,
        name: &str,
        look_up: impl FnOnce() -> Result<OnGrid, Reply>,
    ) -> Result<OnGrid, Reply> {
        // A closed pane's name may already be another pane's.
        let cached = self.cached.get(name).and_then(WeakOnGrid::upgrade);
        if let Some(shown) = cached.filter(|shown| !shown.is_closed()) {
            return Ok(shown);
        }
        let shown = look_up()?;
        self.cached.insert(name.to_string(), shown.downgrade());
        Ok(shown)
    }
}

/// What an event asks the pane's writer for. Nothing for an event that names nothing to do.
pub(crate) fn input_of(input: input_event::Input) -> Option<Input> {
    use input_event::Input as Event;
    let modifiers = |bits: u32| Modifiers(u16::try_from(bits).unwrap_or(0));
    match input {
        Event::Key(key) => Some(Input::Key(owned_key(key))),
        Event::Mouse(mouse) => {
            let action = match mouse.action() {
                proto::MouseAction::Press => MouseAction::Press,
                proto::MouseAction::Release => MouseAction::Release,
                proto::MouseAction::Motion => MouseAction::Motion,
                proto::MouseAction::Unspecified => return None,
            };
            let button = match mouse.button() {
                proto::MouseButton::Left => Some(MouseButton::Left),
                proto::MouseButton::Right => Some(MouseButton::Right),
                proto::MouseButton::Middle => Some(MouseButton::Middle),
                proto::MouseButton::None | proto::MouseButton::Unspecified => None,
            };
            Some(Input::Mouse(MouseEvent {
                action,
                button,
                modifiers: modifiers(mouse.mods),
                position: position(mouse.x, mouse.y),
            }))
        }
        Event::Wheel(wheel) => Some(Input::Wheel(Wheel {
            dx: wheel.dx,
            dy: wheel.dy,
            precise: wheel.precise,
            modifiers: modifiers(wheel.mods),
            position: position(wheel.x, wheel.y),
        })),
        Event::Paste(paste) => Some(Input::Paste { text: paste.text, confirmed: paste.confirmed }),
        Event::Send(send) => sent(&send),
        Event::Focus(focus) => Some(Input::Focus(focus.focused)),
        Event::Perform(input_event::Perform { action: Some(action), key }) => match action {
            perform::Action::Raw(bytes) => Some(Input::Bound(bytes)),
            perform::Action::Reset(_) => Some(Input::Reset),
            perform::Action::ClearScreen(_) => Some(Input::ClearScreen { key: key.map(owned_key) }),
        },
        Event::AnsweredSend(_)
        | Event::TypeKey(_)
        | Event::Perform(input_event::Perform { action: None, .. }) => None,
    }
}

/// A `pane send`, with its keys read the way the config reads a chord, or nothing at all when
/// one of them does not read: a Return after a key that went missing would answer a dialog the
/// key was meant to move first.
fn sent(send: &input_event::Send) -> Option<Input> {
    match sent_input(send) {
        Ok(input) => Some(input),
        Err(refusal) => {
            log::warn(
                "daemon.input.unread_key",
                fields! {
                    "keys" => send.keys.join(" "),
                    "error" => refusal,
                    "impact" => "nothing of this pane send was written, its text included",
                    "check" => "the client sending it checks each key before it sends, so this \
                                is a client that skipped the check or names keys this daemon \
                                does not know - an older daemon than the client",
                },
            );
            None
        }
    }
}

/// Says why `text` is refused: a line of it is longer than the pane's terminal takes.
pub(crate) fn check_canonical_send(pane: &str, io: &PaneIo, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let modes = pty::canonical_input(io.master()).map_err(|why| {
        format!("could not check pane {pane}'s terminal mode: {why}. Nothing was sent.")
    })?;
    let Some(modes) = modes else { return Ok(()) };
    let fenced = io.bracketed_paste().then(|| zeno_vt::encode_paste(text, true));
    if pty::over_canonical_limit(fenced.as_deref().unwrap_or(text.as_bytes()), &modes) {
        return Err(format!(
            "pane {pane} is in canonical mode and accepts at most {} bytes per line including \
             its terminator. Nothing was sent. Pass longer input via a file.",
            pty::CANONICAL_LINE_BYTES
        ));
    }
    Ok(())
}

/// Where a send went.
enum Queued {
    ToProgram,
    ToType(Sent),
}

/// Queues an immediate send for either window connection, with the same guard and refusal, and
/// answers it. The answer waits a moment for the code of a pane that holds rows.
pub(crate) fn send_answered(
    shared: &Shared,
    pane: &str,
    send: &input_event::Send,
    check_canonical: bool,
) -> Reply {
    match queue_send(shared, pane, send, check_canonical) {
        Ok(Queued::ToProgram) => Reply::done(),
        Ok(Queued::ToType(queued)) => queued.reply(),
        Err(refused) => refused,
    }
}

fn queue_send(
    shared: &Shared,
    pane: &str,
    send: &input_event::Send,
    check_canonical: bool,
) -> Result<Queued, Reply> {
    let input = sent_input(send)
        .map_err(|refusal| Reply::refused(format!("nothing was sent: {refusal}")))?;
    let shown = shared.lock().on_grid(pane)?;
    let io = match shown {
        OnGrid::Program(io) => io,
        OnGrid::Rows { view, .. } => {
            return send_to_type(shared, pane, &view, send.clone())
                .map(Queued::ToType)
                .map_err(Reply::refused);
        }
    };
    if check_canonical && let Err(refusal) = check_canonical_send(pane, &io, &send.text) {
        return Err(Reply::refused(format!("{refusal} Use --force to send without checking.")));
    }
    typed_into(shared, pane, &io, input).map(|()| Queued::ToProgram).map_err(Reply::refused)
}

/// Queues a send for the type of a pane that holds rows, or says why nothing was sent.
pub(crate) fn send_to_type(
    shared: &Shared,
    pane: &str,
    view: &View,
    send: input_event::Send,
) -> Result<Sent, String> {
    // What waits now goes to the daemon taking over, which cannot answer for it here.
    if let Some(why) = shared.lock().unavailable() {
        return Err(format!("{why}; nothing was sent"));
    }
    rows_input::send(pane, view, send)
}

pub(crate) fn typed_into(
    shared: &Shared,
    pane: &str,
    io: &PaneIo,
    input: Input,
) -> Result<(), String> {
    if queue_direct(shared, pane, io, input, None) {
        return Ok(());
    }
    Err(if io.input_held_for_handoff() {
        HANDING_OVER.to_string()
    } else if io.discards().is_restarting() {
        format!(
            "pane {pane}'s agent is restarting, so nothing was typed; send it again once it is \
             back"
        )
    } else {
        format!(
            "pane {pane}'s program has stopped reading its input and more waits for it than the \
             daemon holds, so nothing was typed"
        )
    })
}

fn queue_direct(
    shared: &Shared,
    pane: &str,
    io: &PaneIo,
    input: Input,
    receipt: Option<Receipt>,
) -> bool {
    let pressed = match &input {
        Input::Key(key) => key.action != KeyAction::Release,
        // A chord the person bound to text of their own.
        Input::Bound(_) => true,
        _ => false,
    };
    if pressed && let Some(view) = io.view() {
        view.key_pressed();
    }
    if io.holds_first_prompt() && input.has_prompt_text() {
        return shared.lock().queue_before_first_prompt(pane, io, input, receipt);
    }
    io.queue_with_receipt(input, receipt)
}

/// What a `pane send` types, or why it presses too many keys or one that does not read as a
/// chord.
pub(crate) fn sent_input(send: &input_event::Send) -> Result<Input, String> {
    zeno_core::input::check_key_count(send.keys.len())?;
    let keys = send.keys.iter().map(|name| Chord::parse(name).map(Chord::pressed));
    let keys = keys.collect::<Result<Vec<_>, _>>()?;
    Ok(Input::Send { text: send.text.clone(), keys, enter: send.enter })
}

fn owned_key(key: input_event::Key) -> OwnedKey {
    OwnedKey {
        action: match key.action() {
            proto::KeyAction::Release => KeyAction::Release,
            proto::KeyAction::Repeat => KeyAction::Repeated,
            proto::KeyAction::Press | proto::KeyAction::Unspecified => KeyAction::Press,
        },
        code: key.key,
        modifiers: u16::try_from(key.mods).unwrap_or(0),
        consumed_modifiers: u16::try_from(key.consumed_mods).unwrap_or(0),
        unshifted_codepoint: key.unshifted_codepoint,
        composing: key.composing,
        option_as_alt: match key.option_as_alt() {
            proto::OptionAsAlt::Always => OptionAsAlt::Always,
            proto::OptionAsAlt::Left => OptionAsAlt::LeftOnly,
            proto::OptionAsAlt::Right => OptionAsAlt::RightOnly,
            proto::OptionAsAlt::Never | proto::OptionAsAlt::Unspecified => OptionAsAlt::Never,
        },
        text: key.text,
    }
}

/// A surface position in pixels, which never needs more than f32 holds.
#[allow(clippy::cast_possible_truncation)]
fn position(x: f64, y: f64) -> (f32, f32) {
    (x as f32, y as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_whose_pane_closed_is_looked_up_again() {
        let old = PaneIo::idle(1);
        let new = PaneIo::idle(2);
        let serial = |found: Result<OnGrid, Reply>| match found.unwrap() {
            OnGrid::Program(io) => io.serial,
            OnGrid::Rows { .. } => panic!("not a pane of rows"),
        };
        let mut panes = Panes::default();
        assert_eq!(serial(panes.get("p", || Ok(OnGrid::Program(Arc::clone(&old))))), 1);
        assert_eq!(serial(panes.get("p", || panic!("expected cached I/O"))), 1);
        old.mark_closed();
        let found = panes.get("p", || Ok(OnGrid::Program(Arc::clone(&new))));
        assert_eq!(serial(found), 2, "the pane now of that name");
    }
}
