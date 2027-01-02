//! What each request means.
//!
//! Bytes in, bytes out, no FFI: this is where the seam's behavior can be tested without a
//! shell, a window or a linker. [`crate::ffi`] is the shim that lets a C caller reach it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use zeno_core::diagnostics::log::{self, LogLevel};
use zeno_core::diagnostics::sink::JsonLinesSink;
use zeno_core::fields;

use zeno_core::attention::Asker;
use zeno_core::canvas::{self, CanvasDocument, CanvasDocumentKind, CanvasKind};
use zeno_core::composition::workspace::Display;
use zeno_core::composition::{DaemonId, FontSizeChange, Frame, Step, View, WindowName};
use zeno_core::config::{self, CursorStyle};
use zeno_core::daemon_settings::{DEFAULT_SCROLLBACK_BYTES, DaemonSettings};
use zeno_core::daemons::Holding;
use zeno_core::equalize::Evenly;
use zeno_core::font::{self, FontReport};
use zeno_core::input::{
    Action, Chord, CompositionOutcome, InputEvent, KeyEvent, Modifiers, Mouse, MouseAction,
    MouseButton, Wheel, check_sent_keys, composition_outcome,
};
use zeno_core::intent::{
    BackendIntent, Branch, Directory, NewPane, NewPaneBody, NewPaneType, Outcome, PanePlacement,
    Parent, Side,
};
use zeno_core::intent::{CANCEL_TOO_LATE, CompactionGuards, ExpectedSession, nothing_to_cancel};
use zeno_core::intent::{PluginActionStep, PluginPrompt, Refusal};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::pane_text::{self, Scope, rows_of};
use zeno_core::problems::Severity;
use zeno_core::roster::TabStep;
use zeno_core::sentence::ended;
use zeno_core::spanning;
use zeno_core::telemetry::event as usage;
use zeno_core::{PaneKey, Until};
use zeno_daemon_proto::msg_request::{self, Request as Asked};
use zeno_daemon_proto::window_answered::Refusal as ProgramRefusal;

use crate::proto::{self, Request, Response, event, request, response};
use crate::session::machine_links::ForwardUse;
use crate::session::startup::Upgrade;
use crate::session::{self, AttachError, AttachedPane, Keyboard, Resolved, WindowId};
use crate::{command, convert, watch};
use prost::Message;

/// Answers one encoded request.
///
/// Total by construction. A request that will not decode is still answered, because the
/// alternative is a shell that cannot tell "the core refused" from "the core is gone", and
/// those want very different reactions.
pub fn dispatch(request: &[u8]) -> Vec<u8> {
    answered(request, Origin::Window)
}

/// [`dispatch`], for a request that arrived on the command socket rather than from the shell.
///
/// The two are answered alike but for one thing: a tab or pane made through the socket does not
/// take the window out of a conversation, so an agent's `zeno pane new` cannot pull the human
/// out of reading; one the person made from the window does, and shows them what they made.
pub fn dispatch_from_socket(request: &[u8]) -> Vec<u8> {
    answered(request, Origin::Socket)
}

/// Where a request came from: the window's own shell, or the command socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Window,
    Socket,
}

fn answered(request: &[u8], origin: Origin) -> Vec<u8> {
    let response = match Request::decode(request) {
        Ok(request) => {
            let ran = match &request.payload {
                Some(request::Payload::RunAction(asked)) if origin == Origin::Socket => {
                    Some(asked.action.clone())
                }
                _ => None,
            };
            let response = handle(request, origin);
            if let Some(action) = ran {
                session::telemetry::action_run(&action, usage_outcome(&response));
            }
            response
        }
        Err(error) => Response::failure(format!(
            "the core could not decode a request ({error}). Whatever the shell was asking \
             for did not happen and will not be retried. The two sides are generated from \
             one proto/zeno.proto in one build, so this means a stale libzeno.dylib \
             rather than a schema disagreement - check that ./dev built the core this \
             shell is linked against."
        )),
    };
    response.encode_to_vec()
}

/// What a usage record says came of a request. None when its daemon never answered.
fn usage_outcome(response: &Response) -> Option<usage::Outcome> {
    match response.payload {
        Some(response::Payload::Unanswered(_)) => None,
        Some(response::Payload::Failure(_)) => Some(usage::Outcome::Refused),
        _ => Some(usage::Outcome::Ok),
    }
}

fn sync_telemetry() -> Response {
    match session::telemetry_gather::sync() {
        Ok(machines) => Response {
            payload: Some(response::Payload::TelemetrySynced(proto::TelemetrySynced { machines })),
        },
        Err(refusal) => Response::failure(refusal),
    }
}

fn action_used(used: &proto::ActionUsed) -> Response {
    let source = match used.source() {
        proto::ActionSource::Chord => usage::ActionSource::Chord,
        proto::ActionSource::Menu => usage::ActionSource::Menu,
        proto::ActionSource::OmniBar => usage::ActionSource::OmniBar,
        proto::ActionSource::Unspecified => {
            return Response::failure("an action's use was sent without saying how it was picked");
        }
    };
    session::telemetry::action_picked(&used.action, source);
    Response::ok()
}

/// A request whose oneof arrived unset, and the likeliest reason for it.
///
/// Reachable rather than theoretical, and it became so the day the CLI shipped separately: a
/// `zeno` newer than the window it dials sends a payload this build's schema has no arm for,
/// protobuf drops the field number it does not know, and what arrives is a request with
/// nothing in it. Naming the mismatch first is the difference between somebody checking two
/// versions and somebody hunting a bug in request building that is not there.
fn nothing_was_asked() -> Response {
    Response::failure(
        "the core was handed a request with no payload, so there was nothing to do and \
         nothing will be retried. The likely cause is a `zeno` newer than this window: a \
         request this build's schema has no arm for decodes to nothing at all, because \
         protobuf drops a field number it does not know. Check `zeno --version` against the \
         running app, and reach the app's own copy at ~/.zeno/bin/zeno. If the two agree, \
         this is a bug in whatever built the request - the field is a oneof and every arm \
         sets it.",
    )
}

/// The refusal for a request that only the window may send, when a program sent it over the
/// command socket, which every pane can reach.
/// What only the window's own shell may say, refused before anything else when the command
/// socket says it: every pane can reach that socket, and an overlay credits a person's gesture,
/// answers a card or reports what is on screen only on the shell's word.
fn shell_only(request: &Request) -> Option<&'static str> {
    if request.invocation.is_some() {
        return Some("only the window marks a request as a person's own gesture");
    }
    match request.payload.as_ref()? {
        request::Payload::ClosePane(close) if !close.accepted_helpers.is_empty() => {
            Some("only the window can confirm closing a pane with active helpers")
        }
        request::Payload::LayoutOverlays(_)
        | request::Payload::OverlayResponse(_)
        | request::Payload::ConfirmOverlayEffect(_)
        | request::Payload::BeginShellAction(_)
        | request::Payload::LinkMatchOverlay(_) => Some(
            "overlay reports come from the window that draws them. A program answers an \
             overlay with `zeno ui respond`",
        ),
        request::Payload::ReplyToBanner(_)
        | request::Payload::PickBannerAnswer(_)
        | request::Payload::PostFromConversation(_)
        | request::Payload::PickConversationAnswer(_)
        | request::Payload::ConversationSeen(_)
        | request::Payload::SaveDraft(_)
        | request::Payload::LeaveGroup(_)
        | request::Payload::DeleteGroup(_)
        | request::Payload::PauseGroup(_) => Some(
            "only the window acts as the person in a conversation. Use `zeno msg` from a program",
        ),
        _ => None,
    }
}

fn refused_from_the_socket(payload: &request::Payload, from_pane: &str) -> Option<Response> {
    if matches!(payload, request::Payload::ReportGlobalHotkeyProblems(_)) {
        return Some(Response::failure("only the shell reports global hotkey registration"));
    }
    if matches!(payload, request::Payload::QuickTerminalInput(_)) {
        return Some(Response::failure("quick terminal input comes from its panel"));
    }
    if matches!(payload, request::Payload::CanvasPage(_)) {
        return Some(Response::failure("canvas pages are for the shell. Use `zeno canvas read`"));
    }
    // Every pane can reach this socket, and an answer it sent would be handed to whoever asked
    // for a picture as the window's own.
    if matches!(payload, request::Payload::CanvasScreenshotTaken(_)) {
        return Some(Response::failure(
            "a canvas screenshot is sent by the window that draws it. Ask for one with \
             `zeno canvas screenshot`",
        ));
    }
    if matches!(payload, request::Payload::CanvasScrollAnswered(_)) {
        return Some(Response::failure(
            "what came of a scroll is said by the window that draws the canvas. Scroll one with \
             `zeno canvas scroll`",
        ));
    }
    if matches!(payload, request::Payload::WindowScreenshotTaken(_)) {
        return Some(Response::failure(
            "a window's screenshot is sent by the window itself. Ask for one with \
             `zeno window screenshot`",
        ));
    }
    if matches!(payload, request::Payload::InputAnswered(_)) {
        return Some(Response::failure(
            "what came of input is said by the window it went to. Send some with `zeno input`",
        ));
    }
    // Every pane can reach this socket, and a call that says it is a canvas's page would post
    // and act as that canvas. Only the window, for the web view that drew the page, may say so.
    if matches!(payload, request::Payload::CanvasBridgeCall(_)) {
        return Some(Response::failure(
            "a canvas page's calls come from the page itself, through window.zeno. Post with \
             `zeno msg post` and run an action with `zeno action run`",
        ));
    }
    // A page's errors are whatever its web view saw, and only the window has that web view.
    if matches!(payload, request::Payload::ReportCanvasScriptErrors(_)) {
        return Some(Response::failure(
            "a canvas page's script errors are reported by the window that draws it. Read them \
             with `zeno canvas read --json`",
        ));
    }
    if matches!(payload, request::Payload::TerminalLinkClick(_)) {
        return Some(Response::failure("terminal link rules are clicked in the window itself"));
    }
    // `open_urls` is about programs asking, as it is for `zeno open`: it refuses a URL canvas
    // asked for over the command socket and nothing the window sends itself.
    if !session::open_urls_allowed() && asks_for_url_canvas(payload) {
        let reason = "open_urls is set to deny in config.toml";
        log::warn(
            "canvas_url.refused",
            fields! {
                "pane" => from_pane,
                "reason" => reason,
                "impact" => "no URL canvas was opened or written",
            },
        );
        return Some(Response::failure(reason));
    }
    // The page a URL canvas goes to is its web view's to say, and a forward opens a port here.
    if matches!(payload, request::Payload::CanvasForward(_)) {
        return Some(Response::failure(
            "a URL canvas's forwards are asked for by the window that draws it. Forward a port \
             with `zeno forward`",
        ));
    }
    // A drop copies a file of this Mac's, and a click opens a browser without the checks a
    // program's `zeno open` meets: both are the person's own gestures, and every SSH pane can
    // reach this socket.
    if matches!(
        payload,
        request::Payload::DropFiles(_)
            | request::Payload::OpenPaneLink(_)
            | request::Payload::CancelCopy(_)
            | request::Payload::ResolvePaneFiles(_)
            | request::Payload::FetchPaneFile(_)
    ) {
        return Some(Response::failure(
            "dragging and dropping files, clicking links and canceling a copy are the person's \
             to do, in the window itself",
        ));
    }
    if matches!(payload, request::Payload::FindInList(_)) {
        return Some(Response::failure(
            "the window's find bar searches a pane's list. Read its items with `zeno pane items`",
        ));
    }
    if matches!(payload, request::Payload::ActionUsed(_)) {
        return Some(Response::failure(
            "only the window says which actions the person picked; nothing was recorded",
        ));
    }
    if matches!(payload, request::Payload::AnswerPluginPrompt(_)) {
        return Some(Response::failure(
            "a plugin's question is for the person, who answers it in the window that shows it",
        ));
    }
    None
}

fn handle(mut request: Request, origin: Origin) -> Response {
    if origin == Origin::Socket
        && let Some(refusal) = shell_only(&request)
    {
        return Response::failure(refusal);
    }
    if origin == Origin::Window && matches!(request.payload, Some(request::Payload::SendInput(_))) {
        return Response::failure("input is sent from outside the window, with `zeno input`");
    }
    // The window's own requests arrive on its main thread, which is the one that would take the
    // picture or do the scroll this waits for.
    if origin == Origin::Window
        && matches!(
            request.payload,
            Some(
                request::Payload::ScreenshotCanvas(_)
                    | request::Payload::ScreenshotWindow(_)
                    | request::Payload::ScrollCanvas(_)
            )
        )
    {
        return Response::failure(
            "a screenshot or a scroll is asked for from outside the window, with `zeno canvas \
             screenshot`, `zeno window screenshot` or `zeno canvas scroll`",
        );
    }
    // Every other request naming no window means the one in front. A frame is only ever one
    // window's own, and one from a window with no name yet would overwrite the front window's.
    if request.window.is_empty()
        && matches!(request.payload, Some(request::Payload::SetWindowFrame(_)))
    {
        return Response::failure(
            "a window frame named no window, so no window's frame changed. A window reports \
             its frame once the core has given it a name, so the shell sending this has a bug.",
        );
    }
    if let Some(payload) = request.payload.as_mut()
        && let Err(ambiguous) = session::address_panes(payload)
    {
        return Response::failure(ambiguous);
    }
    // Which window this is about, before anything else: the chord below is that window's, and
    // so is every answer that means "this window". A request about the whole app is about none,
    // and is not held up behind the session's lock to find one: the shell logs through here from
    // its main thread, and quitting must not be refused over a window name.
    let resolved = if request.payload.as_ref().is_none_or(about_the_whole_app) {
        Resolved { from: WindowId::default(), to: WindowId::default() }
    } else {
        match session::resolve(&request) {
            Ok(resolved) => resolved,
            Err(refusal) => return Response::failure(refusal),
        }
    };
    let Some(payload) = request.payload else {
        return nothing_was_asked();
    };
    if origin == Origin::Socket
        && let Some(refused) = refused_from_the_socket(&payload, request.from_pane.as_str())
    {
        return refused;
    }

    // A numbered chord is armed by one request and spent by the next, so the rule that
    // ends it is stated here rather than at every caller that could: **a request that only
    // reads keeps it, and anything that changes something clears it** - apart from the few
    // things nobody chose, which `leaves_the_chord_armed` names. So the second press
    // uses it, and a keystroke into a pane, an Escape, another action, a click or a divider
    // drag all take it away. One rule a person can hold, in the one place every request
    // passes through - a list of callers would be a list somebody eventually forgets to add
    // to, and the forgotten one is a chord that fires two gestures later.
    //
    // A request added after this defaults to clearing, which is the safe direction: an
    // over-eager disarm costs a chord, and a stuck one is a window whose numbers lie.
    //
    // Both windows, when a request from one is about the other: the one it came from is where
    // somebody was pressing, and the one answering is the one whose numbers it may change.
    //
    // It costs one uncontended lock on every request, including each keystroke, and that is
    // affordable next to the protobuf decode two lines above it - which allocates, on the same
    // path, for every one of them. Skipping it when nothing can be armed would mean reading
    // whether anything is, which is the same lock.
    if !leaves_the_chord_armed(&payload) {
        let took = session::disarm(resolved.from)
            | (resolved.to != resolved.from && session::disarm(resolved.to));
        if took {
            log_disarm(&payload);
        }
    }

    if origin == Origin::Window && crate::presence::is_use(&payload) {
        crate::presence::used();
    }

    let goes_to_a_tab = goes_to_a_tab(&payload);
    // A person's gesture an observing overlay could credit, tagged before it runs so that what
    // the window shows now, not after, decides which overlay it is for. Tagged in the window the
    // person gestured in, which a request about another window's pane is not.
    let began = match (&request.invocation, origin, &payload) {
        (_, _, request::Payload::BeginShellAction(_)) | (None, ..) | (_, Origin::Socket, _) => None,
        (Some(invocation), Origin::Window, payload) => {
            session::overlays::gesture_began(resolved.from, invocation, payload)
        }
    };
    let response = match payload {
        request::Payload::BeginShellAction(action) => {
            session::overlays::begin_shell_action(resolved.to, request.invocation.as_ref(), &action)
        }
        request::Payload::SendInput(input) => {
            send_input(resolved.to, !request.window.is_empty(), input)
        }
        request::Payload::RunAction(asked)
            if origin == Origin::Socket && !asked.action.starts_with("core.") =>
        {
            let caller_pane =
                (!request.from_pane.is_empty()).then(|| PaneId::new(&request.from_pane));
            run_plugin_action(resolved.to, &asked, true, caller_pane.as_ref())
        }
        payload => {
            route(resolved.to, payload, &request.from_pane, request.keyboard_unless_moved_since)
        }
    };
    if let Some(began) = began {
        session::overlays::gesture_ended(resolved.to, &began, &response);
    }
    // Somebody looking at one window went to a tab in another, so that window comes forward. A
    // request from a pane in the window it is about raises nothing: a script moving its own window's keyboard must not take
    // the screen from whatever is in front.
    // Nor does a late focus that gave way to a move by hand since its press.
    if resolved.to != resolved.from
        && goes_to_a_tab
        && is_ok(&response)
        && session::keyboard_unmoved_since(request.keyboard_unless_moved_since)
    {
        session::raise(resolved.to, request.keyboard_unless_moved_since);
    }
    response
}

/// Whether a request goes to a pane or a tab, which brings the window holding it forward when
/// somebody asked from elsewhere.
fn goes_to_a_tab(payload: &request::Payload) -> bool {
    matches!(payload, request::Payload::FocusTab(_) | request::Payload::FocusPane(_))
}

/// Whether a request moves the keyboard by hand: what somebody clicked or pressed, or a script
/// going to a pane. A request answered late compares the count of these with its press's.
fn moves_keyboard_by_hand(payload: &request::Payload) -> bool {
    matches!(
        payload,
        request::Payload::FocusPane(_)
            | request::Payload::FocusTab(_)
            | request::Payload::FocusRelative(_)
            | request::Payload::FocusTabRelative(_)
            | request::Payload::FocusRosterRelative(_)
            | request::Payload::FocusPaneAt(_)
            | request::Payload::PressNumberedChord(_)
            | request::Payload::FocusHistory(_)
    )
}

fn is_ok(response: &Response) -> bool {
    matches!(response.payload, Some(response::Payload::Ok(_)))
}

/// Whether a request is about the app rather than any one window, so it names none.
fn about_the_whole_app(payload: &request::Payload) -> bool {
    if let request::Payload::RunAction(action) = payload {
        return action.action == "core.toggle_quick_terminal";
    }
    if let request::Payload::ReadKeypadEnter(ask) = payload {
        use proto::read_keypad_enter::Place;
        return !matches!(ask.place, Some(Place::Terminal(_) | Place::Canvas(_)));
    }
    matches!(
        payload,
        request::Payload::Startup(_)
            | request::Payload::LogRecord(_)
            | request::Payload::ActionUsed(_)
            | request::Payload::SyncTelemetry(_)
            | request::Payload::ReadKeyboardMoves(_)
            | request::Payload::ReadBindings(_)
            | request::Payload::ReadAppearance(_)
            | request::Payload::ExpandLinkPreview(_)
            | request::Payload::ReportLinkRules(_)
            | request::Payload::ReportFontFamily(_)
            | request::Payload::AttentionShown(_)
            | request::Payload::ReloadConfig(_)
            | request::Payload::SetQuickTerminal(_)
            | request::Payload::ReportGlobalHotkeyProblems(_)
            | request::Payload::QuickTerminalInput(_)
            | request::Payload::ReadDaemons(_)
            | request::Payload::Quitting(_)
            | request::Payload::BridgeExited(_)
            | request::Payload::BridgeStarted(_)
            | request::Payload::ReadReopening(_)
            | request::Payload::NotReopened(_)
            | request::Payload::AskForWindow(_)
            | request::Payload::ClaimApp(_)
            | request::Payload::AdoptOldState(_)
            | request::Payload::ReplyToBanner(_)
            | request::Payload::DismissBanner(_)
            | request::Payload::HoldBanner(_)
            | request::Payload::PickBannerAnswer(_)
            | request::Payload::LoadEarlier(_)
            | request::Payload::PauseGroup(_)
            | request::Payload::AnswerPluginPrompt(_)
            | request::Payload::SearchPluginPrompt(_)
            | request::Payload::CanvasScreenshotTaken(_)
            | request::Payload::CanvasScrollAnswered(_)
            | request::Payload::WindowScreenshotTaken(_)
            | request::Payload::InputAnswered(_)
    )
}

/// Every request the core answers, one arm each.
///
/// Split from [`handle`] so that the rule above it - which applies to every request alike -
/// is not read as part of a table where each line is about one request only.
// A table with one arm per request: split into helpers it would be the same length with the
// correspondence broken up.
#[allow(clippy::too_many_lines)]
/// Answers one request. `since` is its `keyboard_unless_moved_since`, for the requests that
/// can move the keyboard after waiting on a daemon.
fn route(
    window: WindowId,
    payload: request::Payload,
    from_pane: &str,
    since: Option<u64>,
) -> Response {
    // The count with this request in it, which a focus that would wait hands back for the
    // shell's retry to carry: a move by hand between the two is then one the retry gives way to.
    let pressed = (since.is_none() && moves_keyboard_by_hand(&payload))
        .then(session::note_keyboard_moved_by_hand);
    match payload {
        request::Payload::Startup(startup) => start(&startup),
        request::Payload::LogRecord(record) => write(record),
        request::Payload::ActionUsed(used) => action_used(&used),
        request::Payload::SyncTelemetry(_) => sync_telemetry(),
        request::Payload::AttachPane(attach) => attach_pane(window, &attach.pane_id),
        request::Payload::OpenWindow(open) => open_window(window, &open),
        request::Payload::CloseWindow(_) => {
            session::lifecycle::close_window(window);
            Response::ok()
        }
        request::Payload::AskToCloseWindow(_) => {
            match session::lifecycle::ask_to_close_window(window) {
                Ok(()) => Response::ok(),
                Err(refusal) => Response::failure(refusal),
            }
        }
        request::Payload::StillOpen(_) => {
            session::lifecycle::still_open(window);
            Response::ok()
        }
        request::Payload::NotReopened(not) => {
            session::not_reopened(&not.name, not.keyboard_unless_moved_since);
            Response::ok()
        }
        request::Payload::ReadReopening(read) => Response {
            payload: Some(response::Payload::Reopening(proto::Reopening {
                arrangements: crate::holding::reopening(&read.tab_holders_path),
            })),
        },
        request::Payload::AskForWindow(ask) => ask_for_window(&ask),
        request::Payload::ClaimApp(claim) => claim_app(claim),
        request::Payload::AdoptOldState(adopt) => {
            crate::app_lock::adopt_old_state(&adopt.home);
            Response::ok()
        }
        request::Payload::CreateTab(create) => create_tab(window, &create, since),
        request::Payload::BridgeExited(exited) => bridge_exited(&exited),
        request::Payload::BridgeStarted(started) => bridge_started(&started),
        request::Payload::KeyDown(down) if down.before_input_method => {
            // Escape is no input method's while nothing is composed, and may leave a zoom first.
            if down.key.as_ref().is_some_and(|key| key.key == "Escape") {
                return key_handled(false, false);
            }
            with_pane(window, "a keystroke", |pane| key_down(pane, &down))
        }
        request::Payload::KeyDown(down) => {
            if down.key.as_ref().is_some_and(|key| {
                key.key == "Escape"
                    && key.modifiers.is_empty()
                    && session::zoom::escape(window, true, key.action == "repeated")
            }) {
                let payload = if down.canvas_target.is_some() {
                    response::Payload::CanvasKeyHandled(proto::CanvasKeyHandled { to_view: false })
                } else {
                    response::Payload::KeyHandled(proto::KeyHandled::default())
                };
                return Response { payload: Some(payload) };
            }
            if let Some(target) = down.canvas_target.as_ref() {
                return canvas_key(window, target, down.key.as_ref());
            }
            with_pane(window, "a keystroke", |pane| key_down(pane, &down))
        }
        request::Payload::KeyUp(up) => {
            if up.key.as_ref().is_some_and(|key| key.key == "Escape")
                && session::zoom::escape(window, false, false)
            {
                return if up.canvas_target.is_some() {
                    Response {
                        payload: Some(response::Payload::CanvasKeyHandled(
                            proto::CanvasKeyHandled { to_view: false },
                        )),
                    }
                } else {
                    Response::ok()
                };
            }
            if let Some(target) = up.canvas_target.as_ref() {
                return canvas_key(window, target, up.key.as_ref());
            }
            with_pane(window, "a key release", |pane| key_up(pane, &up))
        }
        request::Payload::SendText(text) => with_pane(window, "text", |pane| {
            pane.input.send_text(&text.text);
            Response::ok()
        }),
        request::Payload::Paste(paste) => paste_into(window, &paste),
        request::Payload::QuickTerminalInput(input) => quick_terminal_input(input),
        request::Payload::ReadImagePasteTarget(ask) => crate::image_paste::target(window, &ask),
        request::Payload::ReadKeypadEnter(ask) => crate::keypad_enter::read(window, &ask),
        request::Payload::PrepareImagePaste(ask) => crate::image_paste::prepare(window, ask),
        request::Payload::PasteImage(image) => crate::image_paste::paste(window, image),
        request::Payload::PerformOnPane(perform) => perform_on_pane(window, &perform),
        request::Payload::Wheel(wheel) => wheel_over(&wheel),
        request::Payload::Mouse(mouse) => mouse_over(&mouse),
        request::Payload::SplitPane(split) => split_pane(window, &split, from_pane, since),
        request::Payload::SetFloatingPane(set) => set_floating_pane(window, &set),
        request::Payload::SetWindowFloat(set) => set_window_float(window, &set),
        request::Payload::OpenCanvas(open) => open_canvas(window, open, from_pane),
        request::Payload::CanvasNavigate(navigate) => canvas_navigate(window, &navigate, from_pane),
        request::Payload::CanvasForward(forward) => canvas_forward(forward),
        request::Payload::CopyMode(copy) => copy_mode(window, &copy),
        request::Payload::CopyModeStep(step) => copy_mode_step(window, &step),
        request::Payload::OpenUrl(open) => {
            open_url(window, &open.url, from_pane, UrlMachine::Caller)
        }
        request::Payload::WriteCanvas(write) => write_canvas(window, write, from_pane),
        request::Payload::ReadCanvas(read) => read_canvas(window, &read, from_pane),
        request::Payload::EmitCanvas(asked) => emit_canvas(window, asked, from_pane),
        request::Payload::ScreenshotCanvas(asked) => screenshot_canvas(window, &asked, from_pane),
        request::Payload::CanvasScreenshotTaken(answer) => {
            crate::asks::canvas_taken(answer);
            Response::ok()
        }
        request::Payload::ScrollCanvas(asked) => scroll_canvas(window, &asked, from_pane),
        request::Payload::CanvasScrollAnswered(answer) => {
            crate::asks::canvas_scrolled(answer);
            Response::ok()
        }
        request::Payload::ScreenshotWindow(proto::ScreenshotWindow {}) => screenshot_window(window),
        request::Payload::WindowScreenshotTaken(answer) => {
            crate::asks::window_taken(answer);
            Response::ok()
        }
        request::Payload::SendInput(input) => send_input(window, false, input),
        request::Payload::InputAnswered(answer) => {
            crate::asks::input_answered(answer);
            Response::ok()
        }
        request::Payload::CanvasPage(page) => canvas_page(&page),
        request::Payload::CanvasBridgeCall(call) => canvas_bridge_call(call),
        request::Payload::ReportCanvasScriptErrors(report) => report_canvas_script_errors(report),
        request::Payload::RemoveFromTab(remove) => {
            answer(session::remove_from_tab(window, &PaneId::new(&remove.pane_id)))
        }
        request::Payload::ReattachPane(reattach) => {
            reattach_pane(window, &reattach.daemon_id, &reattach.pane_id)
        }
        request::Payload::ReconnectSsh(reconnect) => {
            match session::ssh_latency::reconnect(window, &DaemonId::new(&reconnect.daemon_id)) {
                Ok(()) => Response::ok(),
                Err(refusal) => Response::failure(refusal),
            }
        }
        request::Payload::ClosePane(close) => close_pane(window, close, from_pane, false),
        request::Payload::CloseAfterTurn(close) => close_pane(window, close, from_pane, true),
        request::Payload::ReadBindings(_) => read_bindings(),
        request::Payload::ReadWindow(read) => read_window(window, read.layout),
        request::Payload::ReadPane(read) => read_pane(window, &read),
        request::Payload::FindPane(find) => find_pane(window, &find),
        request::Payload::CapturePane(capture) => capture_pane(window, &capture),
        request::Payload::OpenPanePort(open) => open_pane_port(window, &open, from_pane),
        request::Payload::OpenPaneLink(open) => open_pane_link(window, open),
        request::Payload::DropFiles(drop) => crate::file_drop::drop_files(window, &drop),
        request::Payload::CancelCopy(asked) => crate::copies::cancel(asked),
        request::Payload::FindInList(asked) => crate::list_find::find(window, asked),
        request::Payload::ResolvePaneFiles(asked) => crate::pane_file::resolve(window, asked),
        request::Payload::FetchPaneFile(asked) => crate::pane_file::fetch(window, asked),
        request::Payload::SendToPane(send) => send_to_pane(window, &send),
        request::Payload::ReadDaemons(_) => read_daemons(),
        request::Payload::WatchPanes(_) => watch_without_a_socket(),
        request::Payload::ReadAppearance(_) => read_appearance(),
        request::Payload::ExpandLinkPreview(preview) => Response {
            payload: Some(response::Payload::TerminalLinkPreview(session::link_rules::expand(
                preview,
            ))),
        },
        request::Payload::TerminalLinkClick(click) => terminal_link_click(window, click),
        request::Payload::ReportLinkRules(report) => {
            session::link_rules::report(&report.problem);
            Response::ok()
        }
        request::Payload::ReadWindowFrame(read) => read_window_frame(window, &read.screens),
        request::Payload::ReportDisplays(report) => {
            let displays = report.displays.into_iter().map(read_display).collect();
            let frames = report
                .windows
                .into_iter()
                .filter_map(|window| Some((window.name, read_rect(window.frame?))));
            session::report_displays(displays, frames);
            Response::ok()
        }
        request::Payload::ReportFontFamily(report) => report_font_family(&report),
        request::Payload::SetWindowFrame(set) => {
            let frame = set.frame.unwrap_or_default();
            session::set_window_frame(
                window,
                frame.rect.map(read_rect),
                frame.full_screen,
                set.top_left.map(read_rect),
                set.display_id,
                set.by_system,
            );
            // A resize changes every pane's size and nothing a publish would notice.
            watch::publish(&watch::Seen::Layout);
            Response::ok()
        }
        request::Payload::ResizePane(resize) => resize_pane(window, &resize),
        request::Payload::SetSidebarWidth(set) => {
            session::set_sidebar_width(window, set.width);
            Response::ok()
        }
        request::Payload::SetHiddenCollapsed(set) => {
            session::set_hidden_collapsed(window, set.collapsed);
            Response::ok()
        }
        request::Payload::SetTabFolded(set) => {
            session::set_tab_folded(window, &TabId::new(&set.tab_id), set.folded);
            Response::ok()
        }
        request::Payload::SetHelpersOpen(set) => {
            let parent = PaneKey::new(&DaemonId::new(&set.daemon_id), &PaneId::new(&set.pane_id));
            session::set_helpers_open(window, parent, set.open);
            Response::ok()
        }
        request::Payload::SetNeedsYouFolded(set) => {
            session::set_needs_you_folded(window, set.folded);
            Response::ok()
        }
        request::Payload::ToggleSidebar(_) => {
            session::toggle_sidebar(window);
            Response::ok()
        }
        request::Payload::SetQuickTerminal(asked) => match session::quick_terminal::set(&asked) {
            Ok(()) => Response::ok(),
            Err(why) => Response::failure(why),
        },
        request::Payload::ReportGlobalHotkeyProblems(report) => {
            report_global_hotkey_problems(&report);
            Response::ok()
        }
        request::Payload::AdjustFontSize(adjust) => adjust_font_size(window, &adjust.change),
        request::Payload::ReloadConfig(asked) => reload_config(asked),
        request::Payload::MoveTab(moved) => relayed(
            session::move_tab(
                window,
                (!moved.tab_id.is_empty()).then(|| TabId::new(&moved.tab_id)),
                &moved.window,
                (!moved.before.is_empty()).then(|| TabId::new(&moved.before)).as_ref(),
                (!moved.after.is_empty()).then(|| TabId::new(&moved.after)).as_ref(),
            )
            .map(|()| Response::ok()),
        ),
        request::Payload::ZoomPane(zoom) => zoom_pane(window, &zoom),
        request::Payload::ZoomSelection(selection) => zoom_selection(window, &selection),
        request::Payload::FocusPane(focus) if focus.pane_id.is_empty() => Response::failure(
            "a focus request named no pane, so the keyboard stayed where it was. Unlike every \
             other pane request, an empty id has no useful meaning here - it would ask to \
             focus whatever is already focused - so the shell building this has a bug.",
        ),
        // The pane is never absent here, because an empty id was refused by the arm above.
        request::Payload::FocusPane(focus) => {
            match target(window, &focus.daemon_id, &focus.pane_id) {
                Ok(target) => match &target.pane {
                    Some(pane) if focus.without_waiting => {
                        match session::focus_without_waiting(window, &target.daemon, pane) {
                            Ok(true) => focus_waits(&target.daemon, pane, pressed),
                            waits => placed(waits.map(|_| Response::ok()), &target),
                        }
                    }
                    Some(pane) => placed(
                        session::focus_unless_moved(window, &target.daemon, pane, since)
                            .map(|()| Response::ok()),
                        &target,
                    ),
                    None => nothing_to_act_on(window, &target.daemon),
                },
                Err(refusal) => *refusal,
            }
        }
        request::Payload::WindowFocus(focus) => {
            session::window_focused(window, focus.focused, focus.by_workspace);
            Response::ok()
        }
        request::Payload::AttentionShown(shown) => {
            session::attention_shown(&shown);
            Response::ok()
        }
        request::Payload::FocusRelative(step) => focus_relative(window, &step.direction),
        request::Payload::FocusTabRelative(step) => step_tab(window, &step.direction),
        request::Payload::FocusRosterRelative(step) => {
            step_in_roster(window, &step, pressed, since)
        }
        request::Payload::FocusPaneAt(at) => focus_pane_at(window, at.place),
        request::Payload::PressNumberedChord(chord) => press_numbered_chord(window, chord.press),
        request::Payload::FocusAsking(_) => focus_asking(window, since),
        request::Payload::ReadAsking(_) => read_asking(),
        request::Payload::ReadKeyboardMoves(_) => Response {
            payload: Some(response::Payload::KeyboardMoves(proto::KeyboardMoves {
                by_hand: session::keyboard_moves_by_hand(),
            })),
        },
        request::Payload::LayoutOverlays(asked) => session::overlays::layout(window, &asked),
        request::Payload::OverlayResponse(asked) => session::overlays::respond(window, &asked),
        request::Payload::ConfirmOverlayEffect(confirmed) => {
            session::overlays::confirm_effect(window, &confirmed)
        }
        request::Payload::LinkMatchOverlay(asked) => session::overlays::link_match(window, &asked),
        // Answered in `handle`, which holds the invocation it begins under.
        request::Payload::BeginShellAction(action) => {
            session::overlays::begin_shell_action(window, None, &action)
        }
        request::Payload::FocusHistory(walk) => focus_history(window, walk.forward),
        request::Payload::UpgradeZeno(asked) => {
            upgrade(window, asked.run_in_calling_pane, from_pane)
        }
        request::Payload::LeaveGroup(leave) => as_human_in(
            &leave.daemon_id,
            &leave.group,
            "left",
            Asked::Leave(msg_request::Leave { group: Some(leave.group.clone()) }),
        ),
        request::Payload::DeleteGroup(delete) => as_human_in(
            &delete.daemon_id,
            &delete.group,
            "deleted",
            Asked::GroupDelete(msg_request::GroupDelete { group: delete.group.clone() }),
        ),
        request::Payload::ReplyToBanner(reply) => {
            session::banners::reply(&reply.daemon_id, &reply.group, reply.seq, &reply.body)
        }
        request::Payload::DismissBanner(dismiss) => {
            session::banners::dismiss(&dismiss.daemon_id, &dismiss.group, dismiss.seq)
        }
        request::Payload::HoldBanner(hold) => {
            session::banners::hold(&hold.daemon_id, &hold.group, hold.seq, hold.held)
        }
        request::Payload::PickBannerAnswer(pick) => {
            session::banners::pick(&pick.daemon_id, &pick.group, pick.seq, pick.answer)
        }
        request::Payload::ShowConversation(show) => session::conversation::show(
            window,
            &show.daemon_id,
            &show.group,
            &show.placement,
            &show.pane_id,
            &show.new_pane_daemon_id,
            since,
        ),
        request::Payload::CloseConversation(close) => {
            session::conversation::close(window, &close.daemon_id, &close.pane_id, &close.group)
        }
        request::Payload::OpenFold(fold) => {
            session::conversation::open_fold(window, &fold.daemon_id, &fold.group, fold.first)
        }
        request::Payload::ShowWholeMessage(whole) => {
            session::conversation::show_whole(window, &whole.daemon_id, &whole.group, whole.seq)
        }
        request::Payload::PostFromConversation(post) => {
            session::conversation::post(window, &post.daemon_id, &post.group)
        }
        request::Payload::PickConversationAnswer(pick) => session::conversation::pick(
            window,
            &pick.daemon_id,
            &pick.group,
            pick.question,
            pick.answer,
        ),
        request::Payload::SaveDraft(saved) => session::conversation::save_draft(
            window,
            &saved.daemon_id,
            &saved.group,
            zeno_core::conversation::Edit {
                cursor: usize::try_from(saved.cursor).unwrap_or(usize::MAX),
                text: saved.text,
                to: saved.to,
                against_delivery: saved.against_delivery,
                unaddress: saved.unaddress,
                complete: Some(saved.complete).filter(|name| !name.is_empty()),
            },
        ),
        request::Payload::ConversationSeen(seen) => session::conversation::seen(
            window,
            &seen.daemon_id,
            &seen.group,
            seen.through,
            seen.at_end,
        ),
        request::Payload::LoadEarlier(earlier) => {
            session::conversation::load_earlier(&earlier.daemon_id, &earlier.group)
        }
        request::Payload::PauseGroup(pause) => {
            session::conversation::pause(&pause.daemon_id, &pause.group, pause.paused)
        }
        request::Payload::FocusTab(tab) => focus_tab(window, &tab.tab_id),
        request::Payload::ArrangePane(arrange) => arrange_pane(window, &arrange),
        request::Payload::SetSplitRatio(set) => set_split_ratio(window, set),
        request::Payload::EqualizePanes(even) => equalize_panes(window, &even),
        request::Payload::RenamePane(rename) => rename_pane(window, &rename),
        request::Payload::SetPaneColor(set) => set_pane_color(window, &set),
        request::Payload::CompactPane(compact) => compact_pane(window, &compact),
        request::Payload::ClearAgent(clear) => clear_agent(window, &clear),
        request::Payload::MarkUnread(mark) => mark_unread(window, &mark),
        request::Payload::MarkSeen(mark) => mark_seen(window, &mark),
        request::Payload::PaneCompaction(set) => pane_thresholds(window, &set),
        request::Payload::SetPanePluginSettings(set) => set_pane_plugin_settings(window, set),
        request::Payload::RestartAgent(restart) => restart_agent(window, restart),
        request::Payload::RestartType(restart) => restart_type(window, &restart),
        request::Payload::ReopenPane(reopen) => reopen_pane(window, &reopen),
        request::Payload::ReadClosedPanes(_) => read_closed_panes(window),
        request::Payload::SearchOmniBar(search) => crate::omni_bar::search(window, &search),
        request::Payload::ReadContextMenuActions(read) => Response {
            payload: Some(response::Payload::ContextMenuActions(proto::ContextMenuActions {
                items: session::context_menu_actions(window, &read),
            })),
        },
        request::Payload::ListActions(_) => list_actions(window),
        request::Payload::RunAction(asked) => run_action(window, &asked),
        request::Payload::AnswerPluginPrompt(answered) => answer_plugin_prompt(answered),
        request::Payload::RunLua(run) => run_lua(window, run),
        request::Payload::RelayDaemonControl(_) => {
            Response::failure("daemon control relays require a command socket connection")
        }
        request::Payload::SearchPluginPrompt(search) => {
            crate::omni_bar::search_plugin_prompt(search)
        }
        request::Payload::HidePane(hide) => hide_pane(window, &hide),
        request::Payload::ShowPane(show) => show_pane(window, &show),
        request::Payload::ShowHelpers(show) => show_helpers(window, &show, since),
        request::Payload::HideHelpers(hide) => hide_helpers(window, &hide),
        request::Payload::AdoptHelpers(adopt) => adopt_helpers(window, &adopt),
        request::Payload::QuietPane(quiet) => quiet_pane(window, &quiet),
        request::Payload::RenameTab(rename) => rename_tab(window, &rename),
        request::Payload::SetTabColor(set) => set_tab_color(window, &set),
        request::Payload::CloseTab(close) => close_tab(window, &close),
        request::Payload::HideTab(hide) => hide_tab(window, &hide),
        // Answered when the panes have been handed back, not when the message was read. The
        // shell is holding its own termination open on this reply, which is the whole point:
        // everything here has to happen while its bridges are still alive to relay it.
        request::Payload::Quitting(quitting) => {
            session::quitting(quitting.close_sessions);
            Response::ok()
        }
        // The rule at the top has already done this, since this is not a read. Said again
        // here because an arm reading `Response::ok()` alone would look like a request that
        // does nothing, and the second call is free: `disarm` takes the arm and finds none.
        request::Payload::EndNumberedChord(_) => {
            let _ = session::disarm(window);
            Response::ok()
        }
    }
}

/// Whether a request leaves an armed numbered chord alone.
///
/// A question does, which is `zeno_proto::only_reads` and is shared with the CLI, where the
/// same distinction decides whether a command may be asked of every window at once. The other
/// entries are not questions and still leave the chord alone, and are stated here rather than
/// folded into the shared list because they are facts about this rule - a CLI that fanned
/// `PressNumberedChord` out would move the keyboard in every window somebody had open.
///
/// - `PressNumberedChord` is the second press itself, the one request whose whole job is to
///   spend what the first one armed.
/// - Pointer motion with no button held is nobody choosing anything. A first press that brings
///   a tab on screen puts a new pane under a pointer that has not moved, and the shell reports
///   motion from it within a couple of hundred milliseconds - before the second press, which it
///   used to take back (kan a_2tu4NR8WV). A drag is still somebody doing something, and may
///   have begun before the first press, so it takes the chord back like a click.
/// - A key coming up is the end of a press that has already done whatever taking back it was
///   owed. Its own press, and the first press's 1, are both behind it.
fn leaves_the_chord_armed(payload: &request::Payload) -> bool {
    zeno_proto::only_reads(payload)
        || match payload {
            // A canvas page's script calling, or failing, is not the person doing something
            // else.
            // Nor is the shell dropping a reopen that a move by hand outdated: that move is
            // what arms or spends a chord, not the shell saying so afterwards.
            request::Payload::PressNumberedChord(_)
            | request::Payload::KeyUp(_)
            | request::Payload::NotReopened(_)
            | request::Payload::CanvasBridgeCall(_)
            | request::Payload::ReportCanvasScriptErrors(_)
            // A layout pass and a shell's confirmation are the window reporting, not the person.
            | request::Payload::LayoutOverlays(_)
            | request::Payload::ConfirmOverlayEffect(_) => true,
            // So is a card becoming visible or not. A click, a submission or a dismissal is the
            // person.
            request::Payload::OverlayResponse(response) => {
                matches!(response.response, Some(proto::overlay_response::Response::Presented(_)))
            }
            // A match under a pointer that moved is no more a choice than the motion. Pinning
            // one is a click, and dismissing one is an Escape or a click.
            request::Payload::LinkMatchOverlay(link) => match &link.change {
                Some(proto::link_match_overlay::Change::Started(_)) => true,
                Some(proto::link_match_overlay::Change::Ended(ended)) => {
                    ended.reason() != proto::LinkMatchEndReason::Dismissed
                }
                _ => false,
            },
            request::Payload::CopyModeStep(step) => matches!(
                step.kind,
                Some(
                    proto::copy_mode_step::Kind::SyncClampToViewport(_)
                        | proto::copy_mode_step::Kind::Row(_)
                        | proto::copy_mode_step::Kind::Exit(_)
                )
            ),
            request::Payload::Mouse(mouse) => {
                mouse.action == "motion" && matches!(mouse.button.as_str(), "none" | "")
            }
            _ => false,
        }
}

/// Says which request took a numbered chord back, so a chord that ends early can be explained
/// from the run log.
///
/// The request's kind and never its contents: a keystroke or a paste carries what somebody
/// typed. Only reached when an arm was actually taken, so the formatting costs nothing on an
/// ordinary keystroke.
fn log_disarm(payload: &request::Payload) {
    let described = format!("{payload:?}");
    let kind = described.split('(').next().unwrap_or_default();
    log::info("chord.disarmed", fields! { "by" => kind.to_string() });
}

/// Hands back what a pane has printed.
///
/// The pane an agent means is usually not the one it is sitting in, so the daemon comes from
/// the pane rather than from whatever region is focused - `zeno window` names panes across
/// every attached machine, and a name is meant to be enough on its own.
fn read_pane(window: WindowId, read: &proto::ReadPane) -> Response {
    let (daemon, pane) = match drawn_pane(window, &read.daemon_id, &read.pane_id, "read") {
        Ok(found) => found,
        Err(refused) => return Response::failure(refused),
    };
    let scope = if read.turn { Scope::Turn } else { Scope::Newest(read.rows) };
    match session::read_pane(&daemon, &pane, scope) {
        Ok(read) => Response {
            payload: Some(response::Payload::PaneText(proto::PaneText {
                // Counted here rather than by whoever reads the text, and counted the way a
                // tail cuts the same answer - two ideas of what a row is would disagree the
                // moment one of them was fixed.
                rows: u32::try_from(rows_of(&read.text).len()).unwrap_or(u32::MAX),
                text: read.text,
                truncated: read.truncated,
                turn: read.turn,
            })),
        },
        Err(refusal) => Response::failure(refusal),
    }
}

fn find_pane(window: WindowId, find: &proto::FindPane) -> Response {
    let (daemon, pane) = match drawn_pane(window, &find.daemon_id, &find.pane_id, "search") {
        Ok(found) => found,
        Err(refused) => return Response::failure(refused),
    };
    relayed(session::find_pane(&daemon, &pane, &find.text).map(|matches| Response {
        payload: Some(response::Payload::PaneMatches(proto::PaneMatches {
            rows: matches.rows,
            alternate: matches.alternate,
        })),
    }))
}

/// The terminal pane a read-only request names, and the daemon holding it, or why there is none
/// to `verb`.
fn terminal_pane(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
    verb: &str,
) -> Result<(DaemonId, PaneId), String> {
    let (daemon, pane) = any_pane(window, daemon_id, pane_id, verb)?;
    session::require_terminal(&daemon, &pane).map_err(|why| read_elsewhere(&why))?;
    Ok((daemon, pane))
}

/// [`terminal_pane`], or a pane of rows, for a request about the text on its screen.
fn drawn_pane(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
    verb: &str,
) -> Result<(DaemonId, PaneId), String> {
    let (daemon, pane) = any_pane(window, daemon_id, pane_id, verb)?;
    session::require_grid(&daemon, &pane).map_err(|why| read_elsewhere(&why))?;
    Ok((daemon, pane))
}

fn read_elsewhere(why: &str) -> String {
    format!("{why}. A canvas is read with `zeno canvas read`, a conversation with `zeno msg read`")
}

/// The pane of any kind a request names, or the focused one when it names none, and the daemon
/// holding it, or why there is none to `verb`.
fn any_pane(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
    verb: &str,
) -> Result<(DaemonId, PaneId), String> {
    let pane = if pane_id.is_empty() {
        session::focused_pane(window).ok_or_else(|| {
            format!(
                "no pane has this window's keyboard, so there was nothing to {verb}. A request \
                 that names no pane means the focused one, and this window has none - the \
                 attach failed earlier, or the pane it succeeded on exited."
            )
        })?
    } else {
        PaneId::new(pane_id)
    };
    let Some(daemon) = pane_holder(&pane, daemon_id) else {
        return Err(session::why_no_pane(&pane, &format!("there was nothing to {verb}")));
    };
    Ok((daemon, pane))
}

/// Hands back a pane's screen as its daemon captured it, for the caller to decode.
fn capture_pane(window: WindowId, capture: &proto::CapturePane) -> Response {
    let (daemon, pane) =
        match terminal_pane(window, &capture.daemon_id, &capture.pane_id, "capture") {
            Ok(found) => found,
            Err(refused) => return Response::failure(refused),
        };
    let base = (!capture.base.is_empty()).then_some(capture.base.as_str());
    match session::capture_pane(&daemon, &pane, base) {
        Ok(capture) => Response {
            payload: Some(response::Payload::PaneCapture(proto::PaneCapture { capture })),
        },
        Err(refusal) => Response::failure(refusal),
    }
}

/// Opens a port a pane listens on in this window's browser, forwarding it here first when the
/// pane is on an SSH machine. A forward this made for a browser that then could not be opened is
/// removed again, since nothing else would use it.
fn open_pane_port(window: WindowId, open: &proto::OpenPanePort, from_pane: &str) -> Response {
    let (daemon, pane) = match terminal_pane(window, "", &open.pane_id, "find a port for") {
        Ok(found) => found,
        Err(refused) => return Response::failure(refused),
    };
    let port = match session::forward_pane_port(&daemon, &pane, open.port, from_pane) {
        Ok(port) => port,
        Err(refused) => return Response::failure(refused),
    };
    let host = if port.address.is_ipv6() { "[::1]" } else { "127.0.0.1" };
    let url = format!("http://{host}:{}/", port.address.port());
    let opened = open_url(window, &url, from_pane, UrlMachine::Here);
    if let Some(response::Payload::Failure(_)) = &opened.payload {
        if let Some(made) = port.made {
            session::remove_forward(&made);
        }
        return opened;
    }
    Response {
        payload: Some(response::Payload::PanePortOpened(proto::PanePortOpened {
            url,
            reachable_from_asker: port.reachable_from_asker,
        })),
    }
}

/// Forwards a loopback link somebody cmd-clicked in a pane on an SSH machine, and answers at once
/// whether it is doing so: the forward takes SSH round trips, which the shell's main thread must
/// not wait on. PaneLinkOpened carries the outcome. Any other link is left for the shell to open
/// as it is. Not subject to `open_urls`, which is about programs asking: a click is the person.
fn open_pane_link(window: WindowId, open: proto::OpenPaneLink) -> Response {
    let not_forwarding = Response {
        payload: Some(response::Payload::PaneLinkOpening(proto::PaneLinkOpening {
            forwarding: false,
        })),
    };
    let Some(link) = zeno_core::open_url::loopback_link(&open.url) else {
        return not_forwarding;
    };
    let (daemon, pane) = match any_pane(window, &open.daemon_id, &open.pane_id, "open a link from")
    {
        Ok(found) => found,
        Err(refused) => return Response::failure(refused),
    };
    if let Err(refused) = session::require_links(&daemon, &pane) {
        return Response::failure(refused);
    }
    let machine = match session::canvas_navigation::ssh_machine_of_page(&daemon, &pane) {
        Ok(Some(machine)) => machine,
        Ok(None) => return not_forwarding,
        Err(refused) => return Response::failure(refused),
    };
    let window_name = session::window_name(window);
    let opened = move |url: String, error: String| {
        crate::ffi::emit(
            &proto::Event::new(event::Payload::PaneLinkOpened(proto::PaneLinkOpened {
                daemon_id: open.daemon_id.clone(),
                pane_id: open.pane_id.clone(),
                url,
                error,
            }))
            .for_window(&window_name),
        );
    };
    let pane = PaneKey::new(&daemon, &pane);
    let forwarding = move || match forward_link(&machine, Some(&pane), &link, ForwardUse::Browser) {
        Ok(url) => opened(url, String::new()),
        Err(why) => opened(String::new(), why),
    };
    if let Err(error) =
        std::thread::Builder::new().name("pane link forward".into()).spawn(forwarding)
    {
        return Response::failure(format!("could not start forwarding the link: {error}"));
    }
    Response {
        payload: Some(response::Payload::PaneLinkOpening(proto::PaneLinkOpening {
            forwarding: true,
        })),
    }
}

/// Forwards a loopback link of `pane` to `machine`, which is the pane's own or the one its page
/// is on.
fn forward_link(
    machine: &DaemonId,
    pane: Option<&PaneKey>,
    link: &zeno_core::open_url::LoopbackLink,
    used_by: ForwardUse,
) -> Result<String, String> {
    match session::forward_link_port(machine, pane, link.host, link.port, used_by) {
        Ok(local_port) => Ok(link.here(local_port)),
        Err(why) => {
            log::warn(
                "pane_link.forward_failed",
                fields! {
                    "daemon" => machine.to_string(),
                    "pane" => pane.map(|key| key.pane.to_string()).unwrap_or_default(),
                    "port" => link.port,
                    "why" => why.as_str(),
                    "impact" => "a link to a port on the pane's machine did not open here",
                    "check" => "whether the pane's SSH link is up (`zeno window`), and \
                                `zeno forward list` for the coordinator's forward limit",
                },
            );
            Err(format!("could not forward port {}: {why}", link.port))
        }
    }
}

/// Which daemons Zeno has started on this machine, and whether each is still there.
///
/// The half `read_window` cannot answer. That says what *this* window is attached to, which is
/// what makes ending this window's sessions deliberate; a person about to end a stray daemon
/// needs the other half, and until now the only thing that answered it was a build script in
/// this repository walking processes with `pgrep` and `lsof`.
///
/// Every socket is dialed rather than believed. The record is a hint - it says a daemon was
/// started there, not that one is there now - and a census that reported a file as a running
/// process would be worse than none, because the whole use of it is deciding what to end.
fn read_daemons() -> Response {
    let (found, remembered) = match session::daemon_census() {
        Some(found) => (found, true),
        // Nowhere to write records, so nothing was ever remembered. Answered rather than
        // refused, because "Zeno is not keeping this" is a true answer to the question and a
        // caller reading an empty list needs to know which empty it is.
        None => (Vec::new(), false),
    };
    Response {
        payload: Some(response::Payload::Daemons(proto::Daemons {
            daemons: found
                .into_iter()
                .map(|(census, attached_here)| {
                    let (panes, directories, holdings_unknown) = match census.holding {
                        Holding::Known { panes, directories } => {
                            (panes, directories, String::new())
                        }
                        Holding::Unknown(why) => (0, Vec::new(), why),
                        Holding::NotAsked => (0, Vec::new(), String::new()),
                    };
                    proto::KnownDaemon {
                        socket: census.socket,
                        started: i64::try_from(census.started).unwrap_or(i64::MAX),
                        state: census.state.as_str().to_string(),
                        panes,
                        directories,
                        attached_here,
                        version: census.version,
                        holdings_unknown,
                    }
                })
                .collect(),
            remembered,
            answered_without_window: false,
        })),
    }
}

/// Calls a pane what somebody wants to call it.
///
/// Trimmed, and blank reads as taking the name away. A name of spaces is a row that looks
/// empty and cannot be told from an unnamed one, so there is one spelling for "no name"
/// rather than two that render alike.
fn rename_pane(window: WindowId, rename: &proto::RenamePane) -> Response {
    let name = wanted_name(&rename.name);
    act(window, &rename.daemon_id, &rename.pane_id, Keyboard::Follows, |pane| {
        BackendIntent::RenamePane { pane, name }
    })
}

fn set_pane_color(window: WindowId, set: &proto::SetPaneColor) -> Response {
    let color = match zeno_core::color::parse_color_request(&set.color) {
        Ok(color) => color,
        Err(why) => return Response::failure(why),
    };
    act(window, &set.daemon_id, &set.pane_id, Keyboard::StaysPut, |pane| {
        BackendIntent::SetPaneColor { pane, color }
    })
}

/// Compacts the context of the agent in a pane, once it is idle at an empty prompt, and then
/// types the prompt it was asked to carry on with. The keyboard stays where it is: compacting an
/// agent is not looking at it. Says what it waits for when the agent is not at its prompt.
fn compact_pane(window: WindowId, compact: &proto::CompactPane) -> Response {
    let said = |text: &str| Some(text.trim().to_string()).filter(|text| !text.is_empty());
    let (focus, then) = (said(&compact.focus), said(&compact.then));
    let target = match terminal_target(window, &compact.daemon_id, &compact.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let guards = compaction_guards(compact.guards.as_ref());
    let intent = BackendIntent::CompactPane { pane: pane.clone(), focus, then, guards };
    queued_at_prompt(window, &target, &pane, &intent)
}

fn compaction_guards(guards: Option<&proto::CompactionGuards>) -> CompactionGuards {
    let Some(guards) = guards else { return CompactionGuards::default() };
    let session = match (&guards.expect_session, guards.expect_no_session) {
        (Some(session), _) => Some(ExpectedSession::Is(session.clone())),
        (None, true) => Some(ExpectedSession::NoSession),
        (None, false) => None,
    };
    CompactionGuards {
        session,
        context: guards.expect_context,
        unless_pending: guards.unless_pending,
        operation: guards.operation.clone(),
        cancel: guards.cancel,
    }
}

/// Clears the context of the agent in a pane, once it is idle at an empty prompt, as a
/// compaction is typed, and then types the prompt it was asked to start on.
fn clear_agent(window: WindowId, clear: &proto::ClearAgent) -> Response {
    let then = Some(clear.then.trim().to_string()).filter(|then| !then.is_empty());
    let target = match terminal_target(window, &clear.daemon_id, &clear.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let guards = compaction_guards(clear.guards.as_ref());
    let intent = BackendIntent::ClearPane { pane: pane.clone(), then, guards };
    queued_at_prompt(window, &target, &pane, &intent)
}

/// Marks an agent's pane unread, in this window first and then on its daemon, which every other
/// window hears it from. The keyboard stays where it is.
fn mark_unread(window: WindowId, mark: &proto::MarkUnread) -> Response {
    let target = match terminal_target(window, &mark.daemon_id, &mark.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let key = PaneKey::new(&target.daemon, &pane);
    session::mark_unread(&key);
    let intent = BackendIntent::MarkUnread { pane };
    let answer = placed(submit(window, &target.daemon, &intent, Keyboard::StaysPut), &target);
    if matches!(answer.payload, Some(response::Payload::Failure(_))) {
        session::mark_unread_refused(&key);
    }
    answer
}

/// Marks a pane's finish seen on its daemon. This window hears it from there with every other,
/// as it hears a look at the pane in another window.
fn mark_seen(window: WindowId, mark: &proto::MarkSeen) -> Response {
    let target = match terminal_target(window, &mark.daemon_id, &mark.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let intent = BackendIntent::MarkSeen { pane };
    placed(submit(window, &target.daemon, &intent, Keyboard::StaysPut), &target)
}

/// Hands a line for an agent's prompt to its daemon, with the keyboard left where it is, and
/// says what it waits for when the agent is not at its prompt.
fn queued_at_prompt(
    window: WindowId,
    target: &Target,
    pane: &PaneId,
    intent: &BackendIntent,
) -> Response {
    if let Some(guards) = cancel_guards(intent) {
        let asked = session::submit(window, &target.daemon, intent, Keyboard::StaysPut);
        return match asked {
            Ok(outcome) if outcome.already_typed => Response::noted(CANCEL_TOO_LATE),
            Ok(outcome) if outcome.unchanged => {
                Response::noted(nothing_to_cancel(guards.operation.as_deref()))
            }
            asked => placed(asked.map(made_or_ok), target),
        };
    }
    let answer = placed(submit(window, &target.daemon, intent, Keyboard::StaysPut), target);
    if !matches!(answer.payload, Some(response::Payload::Ok(_))) {
        return answer;
    }
    let key = PaneKey::new(&target.daemon, pane);
    let now = session::window(window, false);
    let agent = now.agents.iter().find(|agent| agent.pane == key);
    match agent.and_then(|agent| agent.state.queued_note(agent.facts.subagents)) {
        Some(note) => Response::noted(note),
        None => answer,
    }
}

/// Whether `intent` takes back a queued line rather than queuing one, which waits on nothing.
fn cancel_guards(intent: &BackendIntent) -> Option<&CompactionGuards> {
    match intent {
        BackendIntent::CompactPane { guards, .. } | BackendIntent::ClearPane { guards, .. } => {
            guards.cancel.then_some(guards)
        }
        _ => None,
    }
}

/// Starts what a pane's type runs again. The keyboard stays where it is.
fn restart_type(window: WindowId, restart: &proto::RestartType) -> Response {
    let target = match target(window, &restart.daemon_id, &restart.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let intent = BackendIntent::RestartType { pane, start_over: restart.start_over };
    let outcome = session::submit(window, &target.daemon, &intent, Keyboard::StaysPut);
    placed(outcome.map(|_| Response::ok()), &target)
}

/// Restarts the agent in a pane, in its session, and says what its daemon did. The keyboard
/// stays where it is, and nothing on screen moves: the pane is where it was, running its agent
/// again.
fn restart_agent(window: WindowId, restart: proto::RestartAgent) -> Response {
    let target = match terminal_target(window, &restart.daemon_id, &restart.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let intent = BackendIntent::RestartAgent {
        pane: pane.clone(),
        env: restart.env.into_iter().collect(),
        refuse_with_draft: restart.refuse_with_draft,
    };
    if restart.refuse_with_draft {
        if session::image_held(&target.daemon, &pane) {
            return placed(
                Ok(Response {
                    payload: Some(response::Payload::Restarted(proto::Restarted {
                        pane_id: pane.to_string(),
                        program: String::new(),
                        killed: false,
                        typed: String::new(),
                        prompt_has_draft: true,
                    })),
                }),
                &target,
            );
        }
    } else {
        session::cancel_image(&target.daemon, &pane);
    }
    let outcome = session::submit(window, &target.daemon, &intent, Keyboard::StaysPut);
    if restart.refuse_with_draft
        && let Ok(ref outcome) = outcome
        && !outcome.restarted.as_ref().is_some_and(|restarted| restarted.prompt_has_draft)
    {
        session::cancel_image(&target.daemon, &pane);
    }
    placed(outcome.map(|outcome| restarted(&pane, outcome)), &target)
}

fn restarted(pane: &PaneId, outcome: Outcome) -> Response {
    let Some(restarted) = outcome.restarted else { return Response::ok() };
    Response {
        payload: Some(response::Payload::Restarted(proto::Restarted {
            pane_id: pane.to_string(),
            program: restarted.program,
            killed: restarted.killed,
            typed: restarted.typed,
            prompt_has_draft: restarted.prompt_has_draft,
        })),
    }
}

/// Brings back a pane a machine this window shows remembers closing: the one named, by its id or
/// its callsign as it closed, or else the one this window closed most recently, or failing that
/// the one any closed most recently. A tab it needs is this
/// window's, and the keyboard goes to it only when asked.
fn reopen_pane(window: WindowId, reopen: &proto::ReopenPane) -> Response {
    let found = if reopen.pane.is_empty() {
        session::newest_closed(window)
    } else {
        session::closed_panes(window)
            .into_iter()
            .find(|(_, pane)| pane.id.as_str() == reopen.pane || pane.callsign == reopen.pane)
    };
    let Some((daemon, pane)) = found else {
        return Response::failure(if reopen.pane.is_empty() {
            "no pane closed on a machine this window shows can be reopened, so nothing was: none \
             closed recently enough, or each was reopened already. `reopen_closed_minutes` in the \
             config says how long a closed pane can be reopened."
                .to_string()
        } else {
            format!(
                "no machine this window shows remembers a closed pane called {}, so nothing was \
                 reopened: it was not closed, its time to be reopened is up, or it was reopened \
                 already. `zeno pane reopen --list` lists the ones that can be.",
                reopen.pane
            )
        });
    };
    let _opening = pane.conversation.as_ref().map(|_| {
        zeno_core::diagnostics::poison::lock(&session::conversation::OPENING, "conversation-open")
    });
    if let Some(target) = &pane.conversation
        && let Some((_, callsign)) = session::conversation::open_pane(target)
    {
        return Response::failure(format!(
            "conversation {} is already open in pane {callsign}",
            target.group
        ));
    }
    let keyboard = if reopen.take_focus { Keyboard::Follows } else { Keyboard::StaysPut };
    let outcome = match session::reopen_pane(window, &daemon, &pane, keyboard) {
        Ok(outcome) => outcome,
        Err(refusal) => return relayed(Err(refusal)),
    };
    let reopened = outcome.created.clone().unwrap_or_else(|| pane.id.clone());
    if reopen.take_focus
        && let Err(refusal) = session::focus(window, &daemon, &reopened)
    {
        log::warn(
            "pane.reopened.unfocused",
            fields! {
                "pane" => reopened.to_string(),
                "why" => refusal.detail(),
                "impact" => "the pane is back, and the keyboard stayed where it was",
            },
        );
    }
    let said = outcome.reopened.as_ref();
    Response {
        payload: Some(response::Payload::Reopened(proto::Reopened {
            pane_id: reopened.to_string(),
            daemon_id: daemon.to_string(),
            callsign: outcome.callsign.clone().unwrap_or(pane.callsign),
            resumed: said.is_some_and(|said| said.resumed),
            callsign_taken: said.and_then(|said| said.callsign_taken.clone()).unwrap_or_default(),
            name_taken: said.and_then(|said| said.name_taken.clone()).unwrap_or_default(),
        })),
    }
}

/// Every closed pane the machines this window shows can still reopen, newest first.
fn read_closed_panes(window: WindowId) -> Response {
    let panes = session::closed_panes(window)
        .into_iter()
        .map(|(daemon, pane)| proto::ClosedPane {
            pane_id: pane.id.to_string(),
            parent_callsign: pane
                .parent
                .as_ref()
                .and_then(|parent| session::callsign(&daemon, parent))
                .unwrap_or_default(),
            daemon_id: daemon.to_string(),
            callsign: pane.callsign,
            label: pane.label.unwrap_or_default(),
            cwd: pane.cwd,
            agent: pane.agent.unwrap_or_default(),
            resumes: pane.resumes,
            closed_at_ms: pane.closed_at_ms,
            until_ms: pane.until_ms,
            closed_with_parent: pane.closed_with_parent,
            home: session::home(&daemon).unwrap_or_default(),
            conversation_group: pane.conversation.map(|group| group.group).unwrap_or_default(),
        })
        .collect();
    Response { payload: Some(response::Payload::ClosedPanes(proto::ClosedPanes { panes })) }
}

/// Takes a pane out of every window into the hidden list, its agent still running. The keyboard
/// does not follow it anywhere; one that was on it goes back to the pane last used in its tab.
fn hide_pane(window: WindowId, hide: &proto::HidePane) -> Response {
    let target = match target(window, &hide.daemon_id, &hide.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    placed(session::hide_pane(window, &target.daemon, &pane).map(|()| Response::ok()), &target)
}

/// Brings a parent's hidden helpers into this window together.
fn show_helpers(window: WindowId, show: &proto::ShowHelpers, since: Option<u64>) -> Response {
    let Some(parent) = parent_named(&show.pane_id) else {
        return nobody_named("shown");
    };
    match session::show_helpers(window, &parent, Keyboard::asked(show.take_focus, since)) {
        Ok(true) => {
            if let Some(notice) = &show.notice {
                session::banners::helpers_shown(notice);
            }
            Response::ok()
        }
        Ok(false) => match &show.notice {
            Some(notice) => session::conversation::show(
                window,
                &notice.daemon_id,
                &notice.group,
                "",
                "",
                "",
                since,
            ),
            None => Response::failure(format!(
                "no machine this window follows holds a helper of {parent}, so nothing was shown. \
                 `zeno window` lists each helper under the pane that made it."
            )),
        },
        Err(refusal) => relayed(Err(refusal)),
    }
}

/// Sends a parent's helpers on screen back out of every window.
fn hide_helpers(window: WindowId, hide: &proto::HideHelpers) -> Response {
    let Some(parent) = parent_named(&hide.pane_id) else {
        return nobody_named("hidden");
    };
    relayed(session::hide_helpers(window, &parent).map(|()| Response::ok()))
}

/// Hands one helper, or every helper of a pane, to another pane.
fn adopt_helpers(window: WindowId, adopt: &proto::AdoptHelpers) -> Response {
    let named = |id: &str| (!id.is_empty()).then(|| PaneId::new(id));
    let whom = match (named(&adopt.pane_id), named(&adopt.helpers_of)) {
        (Some(helper), None) => session::Adoptees::Pane(helper),
        (None, Some(old)) => session::Adoptees::HelpersOf(old),
        (helper, _) => {
            return Response::failure(format!(
                "an adoption names one helper or the pane whose helpers to hand over, and this \
                 named {}, so nothing was handed over.",
                if helper.is_some() { "both" } else { "neither" }
            ));
        }
    };
    let heir = named(&adopt.parent).or_else(|| session::focused_pane(window));
    let Some(heir) = heir else {
        return Response::failure(
            "an adoption named no pane to hand the helpers to, and this window's keyboard is on \
             none, so nothing was handed over. Name the new parent.",
        );
    };
    match session::adopt_helpers(window, &whom, &heir) {
        Ok(adoption) => Response {
            payload: Some(response::Payload::Adopted(proto::Adopted {
                helpers: adoption.adopted,
                parent: adoption.parent,
                already: adoption.already,
            })),
        },
        Err(session::NotAdopted::Refused(detail)) => Response::failure(detail),
        Err(session::NotAdopted::Stopped { refusal, adopted, .. }) if adopted.is_empty() => {
            relayed(Err(refusal))
        }
        // Not relayed, which would say nothing moved, and the next may have moved too.
        Err(session::NotAdopted::Stopped {
            refusal: Refusal::Unanswered { detail, .. },
            adopted,
            parent,
        }) => Response::unanswered(format!(
            "{} became helpers of {parent}, and then a machine never answered about the next, \
             which may be its helper now too: {} The rest were not handed over; `zeno \
             window` says whose helper each is.",
            adopted.join(", "),
            ended(&detail)
        )),
        // Not relayed as a refusal, which would say nothing moved.
        Err(session::NotAdopted::Stopped { refusal, adopted, parent }) => {
            Response::failure(format!(
                "{} became helpers of {parent}, and then a machine did not hand over the next: \
                 {} The rest were not handed over; adopting them again hands over what is left.",
                adopted.join(", "),
                ended(refusal.detail())
            ))
        }
    }
}

/// The parent a helpers request names: by the id the window resolved its name to, or by the id
/// it was given for a parent no machine holds any more, whose helpers still carry it.
fn parent_named(pane_id: &str) -> Option<PaneId> {
    (!pane_id.is_empty()).then(|| PaneId::new(pane_id))
}

fn nobody_named(done: &str) -> Response {
    Response::failure(format!(
        "a request about a pane's helpers named no pane, so none were {done}. Name the pane that \
         made them; `zeno window` lists each helper under it."
    ))
}

/// Brings a hidden pane back into this window, with the hidden tab holding it.
fn show_pane(window: WindowId, show: &proto::ShowPane) -> Response {
    if show.pane_id.is_empty() {
        return Response::failure(
            "a request to show a pane named none, so nothing was shown. The pane the keyboard \
             is on is never hidden; `zeno window` lists the hidden ones under `hidden`, with \
             the name to use here.",
        );
    }
    let target = match target(window, &show.daemon_id, &show.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    placed(
        session::show_pane(window, &target.daemon, &pane, show.take_focus).map(|()| Response::ok()),
        &target,
    )
}

/// Sets or removes settings a plugin has for one pane alone, on the pane's daemon, which checks
/// them. Nobody is looking at the pane, so the keyboard stays where it is.
fn set_pane_plugin_settings(window: WindowId, set: proto::SetPanePluginSettings) -> Response {
    if set.set_json.is_empty() && set.unset.is_empty() {
        return Response::failure(format!(
            "nothing was given to set or remove for the `{}` plugin, so nothing was changed",
            set.plugin
        ));
    }
    let target = match target(window, &set.daemon_id, &set.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let intent = BackendIntent::SetPanePluginSettings {
        pane,
        plugin: set.plugin,
        set_json: set.set_json.into_iter().collect(),
        unset: set.unset,
    };
    placed(submit(window, &target.daemon, &intent, Keyboard::StaysPut), &target)
}

/// The compaction thresholds applying to a pane, as the mirror of its daemon holds them.
fn pane_thresholds(window: WindowId, set: &proto::PaneCompaction) -> Response {
    let target = match terminal_target(window, &set.daemon_id, &set.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    let agent = session::agents()
        .into_iter()
        .find(|agent| agent.pane.daemon == target.daemon && agent.pane.pane == pane);
    let Some(agent) = agent else {
        return Response::failure(session::why_no_pane(&pane, "there is nothing to read"));
    };
    let thresholds = agent.thresholds.as_deref().map(convert::thresholds).unwrap_or_default();
    Response { payload: Some(response::Payload::PaneThresholds(thresholds)) }
}

/// Makes a pane quiet or lets it ask again. Being made quiet is not being looked at, so the
/// keyboard stays where it is.
fn quiet_pane(window: WindowId, quiet: &proto::QuietPane) -> Response {
    act(window, &quiet.daemon_id, &quiet.pane_id, Keyboard::StaysPut, |pane| {
        BackendIntent::QuietPane { pane, quiet: quiet.quiet }
    })
}

/// Calls a tab what somebody wants to call it.
///
/// A tab named outright when the caller said which, and otherwise the tab holding the pane
/// the keyboard is on - which is what a chord and a menu item mean, since neither can point
/// at a tab any other way.
fn rename_tab(window: WindowId, rename: &proto::RenameTab) -> Response {
    let name = wanted_name(&rename.name);

    if !rename.tab_id.is_empty() {
        // The daemon comes from the tab, the way it comes from a pane in `act`: a tab name is
        // unique across every attached machine, so a caller that has one has said enough.
        let tab = TabId::new(&rename.tab_id);
        if holder_of(&tab, &rename.daemon_id).is_none() {
            return no_such_tab(&tab, "renamed");
        }
        return relayed(
            session::rename_tab(window, &tab, name.as_deref()).map(|()| Response::ok()),
        );
    }

    let daemon = match resolve_daemon(window, &rename.daemon_id) {
        Ok(daemon) => daemon,
        Err(refusal) => return *refusal,
    };
    let Some((held_by, pane)) = session::keyboard_in_tab(window) else {
        return Response::failure(
            "no pane has this window's keyboard, so there was no tab to rename. A request that \
             names no tab means the one the keyboard is in, and this window has no keyboard - \
             the attach failed earlier, or the pane it succeeded on exited.",
        );
    };
    let daemon = if rename.daemon_id.is_empty() { held_by } else { daemon };
    let Some(tab) = session::tab_of(&daemon, &pane) else {
        return Response::failure(format!(
            "the daemon {daemon} holds no pane called {pane}, so there is no tab to rename and \
             nothing was changed. Most likely it closed while this was in flight."
        ));
    };
    relayed(session::rename_tab(window, &tab, name.as_deref()).map(|()| Response::ok()))
}

fn set_tab_color(window: WindowId, set: &proto::SetTabColor) -> Response {
    let color = match zeno_core::color::parse_color_request(&set.color) {
        Ok(color) => color,
        Err(why) => return Response::failure(why),
    };
    let tab = if set.tab_id.is_empty() {
        // With no machine named either, the tab on screen, and not the hidden one a pane
        // floating over the window sits in.
        let pane = if set.daemon_id.is_empty() {
            session::keyboard_in_tab(window)
        } else {
            match target(window, &set.daemon_id, "") {
                Ok(target) => target.pane.map(|pane| (target.daemon, pane)),
                Err(refusal) => return *refusal,
            }
        };
        let Some(tab) = pane.and_then(|(daemon, pane)| session::tab_of(&daemon, &pane)) else {
            return Response::failure("no tab has the keyboard, so no color was set");
        };
        tab
    } else {
        TabId::new(&set.tab_id)
    };
    relayed(session::set_tab_color(window, &tab, color).map(|()| Response::ok()))
}

/// Closes a tab and every pane in it.
///
/// The tab the keyboard is in when nobody names one, which is what the menu item means and is a
/// fallback `focus_tab` deliberately does not have: going to a tab has no "the one I am already
/// in", and closing one does.
fn close_tab(window: WindowId, close: &proto::CloseTab) -> Response {
    if !close.tab_id.is_empty() {
        let tab = TabId::new(&close.tab_id);
        let Some(daemon) = holder_of(&tab, &close.daemon_id) else {
            return no_such_tab(&tab, "closed");
        };
        return relayed(session::close_tab(window, &daemon, &tab).map(|()| Response::ok()));
    }

    let daemon = match resolve_daemon(window, &close.daemon_id) {
        Ok(daemon) => daemon,
        Err(refusal) => return *refusal,
    };
    let Some((held_by, pane)) = session::keyboard_in_tab(window) else {
        return Response::failure(
            "no pane has this window's keyboard, so there was no tab to close and nothing was \
             changed. A request that names no tab means the one the keyboard is in.",
        );
    };
    let daemon = if close.daemon_id.is_empty() { held_by } else { daemon };
    let Some(tab) = session::tab_of(&daemon, &pane) else {
        return Response::failure(format!(
            "the daemon {daemon} holds no pane called {pane}, so there is no tab to close and \
             nothing was changed. Most likely it closed while this was in flight."
        ));
    };
    relayed(session::close_tab(window, &daemon, &tab).map(|()| Response::ok()))
}

/// Takes a tab out of every window with every pane in it: the named one, or the one the
/// keyboard is in.
fn hide_tab(window: WindowId, hide: &proto::HideTab) -> Response {
    let tab = if hide.tab_id.is_empty() {
        let Some((daemon, pane)) = session::keyboard_in_tab(window) else {
            return Response::failure(
                "no pane has this window's keyboard, so there was no tab to hide and nothing was \
                 changed. A request that names no tab means the one the keyboard is in.",
            );
        };
        let Some(tab) = session::tab_of(&daemon, &pane) else {
            return Response::failure(format!(
                "the daemon {daemon} holds no pane called {pane}, so there is no tab to hide and \
                 nothing was changed. Most likely it closed while this was in flight."
            ));
        };
        tab
    } else {
        TabId::new(&hide.tab_id)
    };
    if session::daemon_holding_tab(&tab).is_none() {
        return no_such_tab(&tab, "hidden");
    }
    relayed(session::hide_tab(window, &tab).map(|()| Response::ok()))
}

/// What a rename was asking for: a name, or none at all.
fn wanted_name(asked: &str) -> Option<String> {
    let asked = asked.trim();
    (!asked.is_empty()).then(|| asked.to_string())
}

/// One press of a font-size chord, on the pane the keyboard is on.
///
/// A direction rather than a size, matching ToggleSidebar: what the chord means is "one more
/// than whatever I have", and the shell does not hold what it has.
fn adjust_font_size(window: WindowId, change: &str) -> Response {
    match FontSizeChange::parse(change) {
        Some(change) => answer(session::adjust_font_size(window, change)),
        None => Response::failure(format!(
            "the core does not know a font size change called {change:?}, so the text stayed \
             the size it was. Only {} exist; the shell builds this from a fixed set, so this \
             is a bug there.",
            FontSizeChange::READABLE.join(", "),
        )),
    }
}

/// Moves the keyboard by a direction rather than to a named pane.
fn focus_relative(window: WindowId, direction: &str) -> Response {
    match Step::parse(direction) {
        Some(step) => answer(session::step(window, step)),
        None => Response::failure(format!(
            "the core does not know a step called {direction:?}, so the keyboard stayed where \
             it was. Only next, previous, left, right, up and down exist; the shell builds \
             this from a fixed set, so this is a bug there."
        )),
    }
}

/// Puts a divider where a drag left it, named by the turns down to it.
fn set_split_ratio(window: WindowId, set: proto::SetSplitRatio) -> Response {
    let tab = TabId::new(set.tab_id);
    let Some(daemon) = holder_of(&tab, &set.daemon_id) else {
        return no_such_tab(&tab, "resized");
    };
    let path =
        set.path.into_iter().map(|second| if second { Branch::Second } else { Branch::First });
    relayed(
        session::set_split_ratio(window, &daemon, &tab, path.collect(), set.ratio).map(made_or_ok),
    )
}

/// Evens out the panes around one, so that nothing has to work out a ratio.
///
/// The keyboard stays where it is, unlike every other verb that moves a divider. Those are one
/// person's chord or drag on one pane and going there is what they meant; this is a statement
/// about an arrangement, made by something that is usually standing in a different pane than
/// the one it named.
fn equalize_panes(window: WindowId, even: &proto::EqualizePanes) -> Response {
    let scope = if even.scope.is_empty() { "tab" } else { &even.scope };
    let Some(evenly) = Evenly::parse(scope) else {
        return Response::failure(format!(
            "the core does not know how to even out a {scope:?}, so nothing moved. Only tab, row \
             and column exist - a row is the panes beside this one and a column is the panes \
             above and below it. Leaving it out means the whole tab."
        ));
    };
    let target = match target(window, &even.daemon_id, &even.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    // A plain failure rather than [`placed`], because most of the ways this refuses are not the
    // daemon declining anything - a tree that has not arrived yet, a pane in no row - and
    // reporting those as a change a daemon would not make names the wrong culprit.
    match session::equalize(window, &target.daemon, &pane, evenly) {
        Ok(()) => Response::ok(),
        Err(Refusal::Unanswered { detail, .. }) => Response::unanswered(detail),
        Err(refusal) => Response::failure(refusal.to_string()),
    }
}

/// One press, after the input method has had its turn.
///
/// The arbitration happens here rather than in the shell because it is a decision, and
/// exactly one thing may come of a press: the text a composition produced, or the key
/// itself, or nothing at all.
fn key_down(pane: &AttachedPane, down: &proto::KeyDown) -> Response {
    if down.before_input_method {
        return match read_key(down.key.as_ref()) {
            Ok(key) => key_handled(false, pane.input.send_before_input_method(&key)),
            Err(refusal) => *refusal,
        };
    }
    let to_pane = match composition_outcome(
        down.was_composing,
        down.committed.as_deref(),
        down.still_composing,
    ) {
        CompositionOutcome::SendNothing => false,
        CompositionOutcome::SendText(text) => {
            pane.input.send_text(&text);
            true
        }
        CompositionOutcome::SendKey => match send_key(pane, down.key.as_ref()) {
            Ok(to_pane) => to_pane,
            Err(refusal) => return *refusal,
        },
    };
    key_handled(to_pane, false)
}

fn key_handled(to_pane: bool, to_type: bool) -> Response {
    let handled = proto::KeyHandled { to_pane, to_type };
    Response { payload: Some(response::Payload::KeyHandled(handled)) }
}

fn key_up(pane: &AttachedPane, up: &proto::KeyUp) -> Response {
    match send_key(pane, up.key.as_ref()) {
        Ok(_) => Response::ok(),
        Err(refusal) => *refusal,
    }
}

fn quick_terminal_input(request: proto::QuickTerminalInput) -> Response {
    use proto::quick_terminal_input::Input;
    let Some(pane) = session::quick_terminal::input_pane(request.presentation) else {
        return Response::failure("the quick terminal presentation has ended");
    };
    match request.input {
        Some(Input::KeyDown(down)) => key_down(&pane, &down),
        Some(Input::KeyUp(up)) => key_up(&pane, &up),
        Some(Input::Text(text)) => {
            pane.input.send_text(&text);
            Response::ok()
        }
        Some(Input::Paste(text)) => {
            pane.input.paste(&text, false);
            Response::ok()
        }
        None => Response::failure("the quick terminal input was empty"),
    }
}

fn canvas_key(
    window: WindowId,
    target: &proto::CanvasKeyTarget,
    key: Option<&proto::KeyEvent>,
) -> Response {
    let key = match key.map(convert::key) {
        Some(Ok(key)) => key,
        Some(Err(why)) => return Response::failure(why),
        None => return Response::failure("the canvas key was missing"),
    };
    let daemon = DaemonId::new(&target.daemon_id);
    let pane = PaneId::new(&target.pane_id);
    // Every key, `[text]` chords included: those are bytes for a terminal, and a canvas has none.
    // A field in the page wants ⌘⌫ and ⌥← to edit its text, as every other macOS field does.
    let input = session::canvas_with_keyboard(window, &daemon, &pane);
    let held_for_a_type = || session::keys_held_for_types().takes(&key);
    let of_pane = input.as_ref().filter(|_| !target.in_address_field);
    // Except a URL canvas's own chords, which are no menu's and so arrive here.
    let takes_steps =
        input.is_some() && session::canvas_navigation::require_url_canvas(&daemon, &pane).is_ok();
    let action = key.bound(|key| {
        let action = takes_steps.then(|| session::canvas_navigation::action_for_key(key));
        match action.flatten() {
            None if of_pane.is_some_and(|input| input.takes(key)) => Some(None),
            None => None,
            action => Some(action),
        }
    });
    if let Some(action) = action.flatten() {
        let asked = proto::RunAction {
            action: action.catalog_id(),
            daemon_id: target.daemon_id.clone(),
            pane: target.pane_id.clone(),
            ..proto::RunAction::default()
        };
        let ran = run_core_action(window, &asked);
        if !matches!(ran.payload, Some(response::Payload::Ok(_))) {
            return ran;
        }
        // No release came for a key let go under ⌘, and this press ends that one.
        held_for_a_type();
        return canvas_key_handled(false);
    }
    canvas_key_handled(match input {
        Some(_) if target.in_address_field => !held_for_a_type(),
        Some(input) => !input.send_to_type(&key),
        None => {
            held_for_a_type();
            false
        }
    })
}

fn canvas_key_handled(to_view: bool) -> Response {
    Response {
        payload: Some(response::Payload::CanvasKeyHandled(proto::CanvasKeyHandled { to_view })),
    }
}

/// Sends a key to the pane unless the keymap or the pane's type takes it, and says whether the
/// pane's program got it.
fn send_key(pane: &AttachedPane, key: Option<&proto::KeyEvent>) -> Result<bool, Box<Response>> {
    read_key(key).map(|key| pane.input.send(&key))
}

fn read_key(key: Option<&proto::KeyEvent>) -> Result<KeyEvent, Box<Response>> {
    let Some(key) = key else {
        return Err(Box::new(Response::failure(
            "the core was handed a keystroke with no key in it, so nothing reached the pane. \
             This is a bug in the shell's request building rather than a state worth \
             recovering from.",
        )));
    };
    convert::key(key).map_err(|reason| Box::new(Response::failure(reason)))
}

/// A paste, into the pane with the keyboard or the one a held paste named.
fn paste_into(window: WindowId, paste: &proto::Paste) -> Response {
    if paste.pane_id.is_empty() {
        return with_pane(window, "a paste", |pane| {
            pane.input.paste(&paste.text, paste.confirmed);
            Response::ok()
        });
    }
    match named_pane(&paste.daemon_id, &paste.pane_id) {
        Ok(pane) => {
            pane.input.paste(&paste.text, paste.confirmed);
            Response::ok()
        }
        Err(refusal) => *refusal,
    }
}

/// Ghostty's clear_screen or reset, on the pane with the keyboard, for its daemon to carry out.
fn perform_on_pane(window: WindowId, perform: &proto::PerformOnPane) -> Response {
    let key = match perform.key.as_ref().map(convert::key).transpose() {
        Ok(key) => key,
        Err(why) => return Response::failure(why),
    };
    match &perform.action {
        Some(proto::perform_on_pane::Action::Clear(_)) => {
            with_pane(window, "a clear_screen", |pane| {
                pane.input.clear_screen(key.as_ref());
                Response::ok()
            })
        }
        Some(proto::perform_on_pane::Action::ResetTerminal(_)) => {
            with_pane(window, "a reset", |pane| {
                pane.input.reset();
                Response::ok()
            })
        }
        None => Response::failure(
            "a PerformOnPane named no action, so nothing was done; the shell sending it is out of \
             step with this core"
                .to_string(),
        ),
    }
}

/// A wheel turn over a pane. Its daemon scales it by `scroll_multiplier`, which it was told
/// with the rest of the config.
fn wheel_over(wheel: &proto::Wheel) -> Response {
    let Some(modifiers) = Modifiers::parse(&wheel.modifiers) else {
        return unknown_modifiers(&wheel.modifiers, "wheel turn");
    };
    let event = Wheel {
        dx: wheel.dx,
        dy: wheel.dy,
        precise: wheel.precise,
        momentum: u8::try_from(wheel.momentum).unwrap_or_default(),
        modifiers,
        x: wheel.x,
        y: wheel.y,
    };
    pointer(&wheel.daemon_id, &wheel.pane_id, InputEvent::Wheel(event))
}

fn mouse_over(mouse: &proto::Mouse) -> Response {
    let Some(modifiers) = Modifiers::parse(&mouse.modifiers) else {
        return unknown_modifiers(&mouse.modifiers, "click");
    };
    let action = match mouse.action.as_str() {
        "press" => MouseAction::Press,
        "release" => MouseAction::Release,
        "motion" => MouseAction::Motion,
        other => {
            return Response::failure(format!(
                "the core does not know a mouse action called {other:?}, so it reached the pane \
                 as nothing. Only press, release and motion exist."
            ));
        }
    };
    let button = match mouse.button.as_str() {
        "none" | "" => MouseButton::None,
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        other => {
            return Response::failure(format!(
                "the core does not know a mouse button called {other:?}, so it reached the \
                 pane as nothing. Only none, left, right and middle exist."
            ));
        }
    };
    let event = Mouse { action, button, modifiers, x: mouse.x, y: mouse.y };
    pointer(&mouse.daemon_id, &mouse.pane_id, InputEvent::Mouse(event))
}

fn pointer(daemon_id: &str, pane_id: &str, event: InputEvent) -> Response {
    match named_pane(daemon_id, pane_id) {
        Ok(pane) => {
            pane.input.pointer(event);
            Response::ok()
        }
        Err(refusal) => *refusal,
    }
}

/// A pane this window draws, named by both its daemon and itself, since two daemons hand out
/// the same pane names.
fn named_pane(daemon_id: &str, pane_id: &str) -> Result<Arc<AttachedPane>, Box<Response>> {
    let daemon = DaemonId::new(daemon_id);
    let pane = PaneId::new(pane_id);
    if let Some(held) = session::attached_pane(&daemon, &pane) {
        return Ok(held);
    }
    session::require_terminal(&daemon, &pane).map_err(|why| Box::new(Response::failure(why)))?;
    Err(Box::new(Response::failure(format!(
        "this window is not drawing pane {pane} of {daemon}, so nothing reached it. Most \
             likely it closed or moved to another tab while this was in flight."
    ))))
}

fn unknown_modifiers(modifiers: &[String], what: &str) -> Response {
    Response::failure(format!(
        "the core does not know one of the modifiers {modifiers:?}, so that {what} reached the \
         pane as nothing rather than as the wrong one."
    ))
}

/// Runs something against the pane the keyboard feeds, or explains why there is not one.
///
/// A bare `zeno` legitimately has no pane - it is the renderer check - so this is a
/// refusal rather than an error, and it says which input went nowhere so a log reads as
/// something other than silence.
///
/// The session's lock is released before `act` runs. Sending can be a round trip to a
/// daemon, and holding the session across one would stall every event arriving from every
/// other daemon behind a wedged one.
fn with_pane(
    window: WindowId,
    what: &str,
    act: impl FnOnce(&AttachedPane) -> Response,
) -> Response {
    match session::keyboard_pane(window) {
        Ok(Some(pane)) => act(&pane),
        Err(why) => Response::failure(why),
        Ok(None) => Response::failure(format!(
            "no pane has this window's keyboard, so {what} went nowhere. A window with no \
             pane named is the renderer check and this is expected there; anywhere else it \
             means the attach failed earlier, or the pane it succeeded on has since exited, \
             and that is the event worth reading."
        )),
    }
}

/// Gives a pane a bridge, for somebody looking at one the window has stopped drawing.
///
/// Nothing is sent to a daemon and nothing is spawned here, which is what makes this different
/// from every other pane verb. A bridge is a surface's command and the shell owns the
/// surfaces, so asking for one is counting it and publishing - the same mechanism a bridge
/// that ended goes through, reached by the other door.
///
/// Refused for a pane no mirror in this window holds, rather than counted and published for a
/// name that reaches nothing. Unlike the verbs that go to a daemon, there is no request on its
/// way that could make an unknown name right a moment later: this acts on what this window
/// already knows, so what it knows is the answer.
fn reattach_pane(window: WindowId, daemon_id: &str, pane_id: &str) -> Response {
    let target = match target(window, daemon_id, pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    if let Err(why) = session::require_grid(&target.daemon, &pane) {
        return Response::failure(why);
    }
    let key = PaneKey::new(&target.daemon, &pane);
    if !session::reattach(&key) {
        let why = session::why_no_pane(&pane, "there was nothing to give a bridge to");
        return Response::failure(why);
    }
    Response::ok()
}

fn terminal_target(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
) -> Result<Target, Box<Response>> {
    let target = target(window, daemon_id, pane_id)?;
    if let Some(pane) = target.pane.as_ref() {
        session::require_terminal(&target.daemon, pane)
            .map_err(|why| Box::new(Response::failure(why)))?;
    }
    Ok(target)
}

fn zoom_pane(window: WindowId, zoom: &proto::ZoomPane) -> Response {
    let Ok(mode) = proto::ZoomMode::try_from(zoom.mode) else {
        return Response::failure("unknown zoom mode");
    };
    let resolved = zoom
        .pane_ids
        .iter()
        .map(|id| {
            let target = target(window, &zoom.daemon_id, id)?;
            target
                .pane
                .map(|pane| PaneKey::new(&target.daemon, &pane))
                .ok_or_else(|| Box::new(nothing_to_act_on(window, &target.daemon)))
        })
        .collect::<Result<Vec<_>, _>>();
    let mut refs = match resolved {
        Ok(refs) => refs,
        Err(response) => return *response,
    };
    let anchor = if mode == proto::ZoomMode::Set {
        let Some(first) = refs.first() else {
            return Response::failure("choose at least one tiled pane to zoom");
        };
        first.clone()
    } else {
        let target = match target(window, &zoom.daemon_id, &zoom.pane_id) {
            Ok(target) => target,
            Err(refusal) => return *refusal,
        };
        let Some(pane) = target.pane else { return nothing_to_act_on(window, &target.daemon) };
        PaneKey::new(&target.daemon, &pane)
    };
    if refs.is_empty() && matches!(mode, proto::ZoomMode::Add | proto::ZoomMode::Remove) {
        refs.push(anchor.clone());
    }
    relayed(session::zoom::change(window, &anchor, &refs, mode).map(|()| Response::ok()))
}

fn zoom_selection(window: WindowId, selection: &proto::ZoomSelection) -> Response {
    use proto::zoom_selection::Mode;
    let Ok(mode) = Mode::try_from(selection.mode) else {
        return Response::failure("unknown zoom selection mode");
    };
    if mode == Mode::Clear {
        session::zoom::clear_selection(window);
        return Response::ok();
    }
    let target = match target(window, &selection.daemon_id, &selection.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane else { return nothing_to_act_on(window, &target.daemon) };
    relayed(
        session::zoom::select(window, &PaneKey::new(&target.daemon, &pane), mode)
            .map(|()| Response::ok()),
    )
}

/// Builds an intent about a pane and asks for it.
fn act(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
    keyboard: Keyboard,
    build: impl FnOnce(PaneId) -> BackendIntent,
) -> Response {
    let target = match target(window, daemon_id, pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    placed(submit(window, &target.daemon, &build(pane), keyboard), &target)
}

fn close_pane(
    window: WindowId,
    close: proto::ClosePane,
    from_pane: &str,
    after_turn: bool,
) -> Response {
    let by = (!from_pane.is_empty()).then(|| PaneId::new(from_pane));
    let keyboard = if after_turn { Keyboard::StaysPut } else { Keyboard::Follows };
    act(window, &close.daemon_id, &close.pane_id, keyboard, |pane| BackendIntent::ClosePane {
        pane,
        by,
        after_turn,
        accepted_helpers: close.accepted_helpers,
    })
}

/// Which machine a request is about, and which of its panes.
///
/// One rule for every verb that takes a ref, because they all take the same kind of ref. A
/// verb reading it its own way is a request sent to the wrong machine and blamed on the pane,
/// which is what `zeno tab new --pane` did whenever the keyboard was on the other machine.
///
/// - A request that names a pane acts on the machine holding it. A pane name is Zeno's own
///   and unique across every attached machine, so it already says which - and asking a caller
///   to name the machine too would mean a CLI could not reach a devenv pane without first
///   working out where it lives.
/// - A request that names a machine and no pane acts on that machine, on the pane its region
///   has the keyboard on. This is what `--daemon` is for, and the only way to say "over
///   there" about a machine you have no pane on.
/// - A request that names neither acts on the machine the keyboard is on, which is what a
///   keybinding means and a keybinding is the common caller. A click names both, having read
///   them off the view it was rendered from.
/// - A request that names both, and names a machine that is not the one holding the pane, is
///   refused. The two cannot both be right, and either answer to a contradiction is a request
///   somebody did not make - so this is the one place the fourth case is decided rather than
///   guessed at by each verb.
///
/// The pane is optional, because a machine can have nothing on screen. What that means is the
/// caller's to say: `tab new` and `pane new` turn it into a new tab there, and the verbs that need
/// something to act on refuse.
fn target(window: WindowId, daemon_id: &str, pane_id: &str) -> Result<Target, Box<Response>> {
    if !pane_id.is_empty() {
        let pane = PaneId::new(pane_id);
        let (daemon, held) = match session::daemon_holding(&pane) {
            Some(holder) if daemon_id.is_empty() => (holder, true),
            Some(holder) if holder.as_str() != daemon_id => {
                return Err(Box::new(held_elsewhere(&pane, &holder, daemon_id)));
            }
            Some(_) => (resolve_daemon(window, daemon_id)?, true),
            // No mirror has heard of this pane. Usually a name read off a window state that
            // has moved on, and sometimes a pane the backend has only just made - so the
            // request goes anyway, because refusing here would refuse one that is about to be
            // right. What it must not do is take the resulting refusal at face value: it comes
            // from whichever machine has the keyboard, about a pane that machine never held.
            None if daemon_id.is_empty() && session::focused_daemon(window).is_none() => {
                let why = session::why_no_pane(&pane, "nothing happened");
                return Err(Box::new(Response::failure(why)));
            }
            None => (resolve_daemon(window, daemon_id)?, false),
        };
        return Ok(Target { daemon, pane: Some(pane), held });
    }
    let daemon = resolve_daemon(window, daemon_id)?;
    // Checked here rather than inside `resolve_daemon`, because this is the one branch a name
    // somebody typed arrives on; every other caller reads the daemon off the view it was drawn
    // from.
    if !daemon_id.is_empty() && !session::is_following(&daemon) {
        return Err(Box::new(no_such_daemon(window, &daemon)));
    }
    let pane = session::focused_pane_on(window, &daemon);
    Ok(Target { daemon, pane, held: true })
}

/// What a request turned out to be about.
struct Target {
    daemon: DaemonId,
    pane: Option<PaneId>,

    /// Whether any mirror in this window holds that pane.
    ///
    /// False is the case `placed` exists for, and it is not the same thing as the pane not
    /// existing: a pane the backend made a moment ago is unknown to every mirror too. The two
    /// are only told apart by what the daemon answers.
    held: bool,
}

/// Answers about a pane no machine holds, instead of relaying what one machine said about it.
///
/// A request naming a pane no mirror has heard of is sent to whichever machine has the
/// keyboard, because it may be a pane that machine has only just made. When it is not, that
/// machine answers - correctly, on its own terms - that it does not hold the pane, and naming
/// one machine while two are attached reads as "it exists on the other one, and this went to
/// the wrong machine". The far commoner cause is a name read off a window state that has moved
/// on, and the relayed answer rules that out by blaming a race.
///
/// So the reply is replaced, with the sentence `read_pane` already uses: no machine, both
/// causes, and the command that resolves it. Only for `Refusal::NotThere`, which is the daemon
/// saying it does not hold what was named - anything else is relayed as it stands.
fn placed(answer: Result<Response, Refusal>, target: &Target) -> Response {
    match answer {
        Ok(response) => response,
        Err(Refusal::NotThere(detail)) if !target.held && target.pane.is_some() => {
            let pane = target.pane.as_ref().expect("the guard above checked for one");
            log::info(
                "pane.unknown_everywhere",
                fields! {
                    "pane" => pane.to_string(),
                    "asked" => target.daemon.to_string(),
                    "said" => detail,
                },
            );
            Response::failure(session::why_no_pane(pane, "nothing happened"))
        }
        Err(refusal) => relayed(Err(refusal)),
    }
}

/// A submitted request whose refusal is relayed as it stands.
///
/// The twin of [`placed`], for the verbs that worked out what they were about before asking: a
/// tab resolved by `holder_of`, a new tab on a machine somebody named. Those cannot have been
/// sent to a machine that never held what they named, so the daemon's own answer is about the
/// request rather than about the routing.
pub(crate) fn relayed(answer: Result<Response, Refusal>) -> Response {
    match answer {
        Ok(response) => response,
        Err(Refusal::Unanswered { detail, made }) => unanswered(&detail, made.as_ref()),
        Err(Refusal::CloseBlocked { detail, helpers }) => Response {
            payload: Some(response::Payload::Failure(proto::Failure {
                reason: daemon_refusal_reason(&detail),
                active_helpers: helpers
                    .into_iter()
                    .map(|helper| proto::failure::ActiveHelper {
                        pane_id: helper.pane.to_string(),
                        name: helper.name,
                    })
                    .collect(),
            })),
        },
        Err(refusal) => refused(refusal.detail()),
    }
}

/// Why a request that named no pane found none.
///
/// Two states with two ways out, so they get a message each. A machine holding no panes at all
/// wants one made on it. A machine whose tabs in this window are all off screen wants one of
/// them named or gone to.
fn nothing_to_act_on(window: WindowId, daemon: &DaemonId) -> Response {
    if session::holding_nothing(window, daemon) {
        return Response::failure(format!(
            "the daemon {daemon} holds no panes in this window, so a request that named no pane \
             had nothing to act on and nothing happened. `zeno pane new --daemon {daemon}` \
             makes it a pane; every other verb needs one to already be there."
        ));
    }
    Response::failure(format!(
        "none of the daemon {daemon}'s tabs in this window is on screen, so a request that named \
         no pane had nothing to act on and nothing happened. A request that names no pane means \
         the pane that machine has the keyboard on, or its first in the tab on screen; name the \
         pane, or go to one of its tabs with `zeno tab focus`."
    ))
}

/// Why a name somebody gave a machine reached no machine.
fn no_such_daemon(window: WindowId, daemon: &DaemonId) -> Response {
    if session::is_attaching(daemon) {
        return Response::failure(format!(
            "the daemon {daemon} is still being attached, so nothing was done. It did not \
             answer when this window opened, and Zeno keeps trying; ask again once it has, \
             which `zeno window` shows by listing it. The window's problems say what the last \
             attempt ran into."
        ));
    }
    let attached = session::attached_daemons(window);
    let held = if attached.is_empty() {
        "this window is following none".to_string()
    } else {
        format!(
            "the ones it has are {}",
            attached.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
        )
    };
    let unattached = if session::is_configured(daemon) {
        " This window is not attached to that machine yet."
    } else {
        ""
    };
    Response::failure(format!(
        "this window is following no daemon called {daemon}, so nothing was done - {held}. A \
         machine's name is the `id` of its `[[daemon]]` block and is what `zeno window` \
         prints beside it.{unattached}"
    ))
}

/// Why a request naming a pane and a machine that disagree is refused.
///
/// Acting on either one would be acting on a request nobody made. Taking the machine sends the
/// pane's name to a daemon that does not hold it, which answers that it is not showing that
/// pane and it most likely closed while the request was in flight - a race blamed for a
/// caller's mistake, which is the shape of answer 9450c3c was written to stop Zeno giving.
/// Taking the pane would quietly discard a field somebody filled in on purpose.
///
/// Only the raw request surface can produce this. The CLI puts `--pane` and `--daemon` in one
/// clap group, and the window reads both off a single view, so the two agree by construction
/// there. Something driving the socket has neither guard, and this is what tells it.
fn held_elsewhere(pane: &PaneId, holder: &DaemonId, named: &str) -> Response {
    Response::failure(format!(
        "the pane {pane} is on {holder} and this request named the machine {named}, so \
         nothing was done - the two cannot both be right. A pane's name is Zeno's own and \
         unique across every attached machine, so it is already a complete address: send this \
         again naming only the pane. Naming a machine instead of a pane is for one you have no \
         pane on yet, which is what `--daemon` is for."
    ))
}

/// Makes a tab, in the directory of the pane the request came from.
///
/// The directory is resolved here rather than left to the daemon. A new tab has nothing to
/// inherit from, so the daemon would start it in a home directory - and the answer somebody
/// pressing the key means is "where I already am", which the mirror already knows.
fn create_tab(window: WindowId, create: &proto::CreateTab, since: Option<u64>) -> Response {
    if create.hidden && create.take_focus {
        return Response::failure(zeno_core::making::HIDDEN_AND_FOCUSED);
    }
    let mut new = new_terminal(&create.cwd, &create.run, &create.name, create.quiet, None);
    new.show_in_sidebar = create.show_in_sidebar;
    let keyboard = Keyboard::asked(create.take_focus, since);

    make_tab(window, &create.daemon_id, &create.pane_id, keyboard, new, create.hidden)
}

fn make_tab(
    window: WindowId,
    daemon_id: &str,
    pane_id: &str,
    keyboard: Keyboard,
    new: NewPane,
    hidden: bool,
) -> Response {
    let target = match tab_target(window, daemon_id, pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    if !target.held && matches!(new.body, NewPaneBody::Canvas { .. }) {
        return Response::failure(session::why_no_pane(
            &PaneId::new(pane_id),
            "there was nothing for the canvas to be opened from",
        ));
    }
    open_a_tab(window, &target.daemon, target.pane.as_ref(), keyboard, new, hidden)
}

fn tab_target(window: WindowId, daemon_id: &str, pane_id: &str) -> Result<Target, Box<Response>> {
    // A window showing nothing, answered before anything else because every rule below starts
    // from a machine and here nobody has named one - not the request, and not the keyboard.
    // ⌘T is the one request that can refill such a window, so Zeno picks the machine: the
    // first local daemon, and any daemon at all when none of them is local. Launch makes the
    // same choice and stops at local, because filling an empty window is Zeno's own idea and
    // making things on somebody else's machine uninvited is a bigger claim.
    if pane_id.is_empty() && daemon_id.is_empty() && session::focused_daemon(window).is_none() {
        let chosen =
            session::first_local_daemon(window).or_else(|| session::first_attached_daemon(window));
        let Some(daemon) = chosen else {
            return Err(Box::new(Response::failure(
                "this window has no daemon to make a tab on, so nothing was opened. A window \
                 with nothing attached looks like this, and so does the renderer check - the \
                 daemon.unavailable records above say which, if a daemon was meant to be there.",
            )));
        };
        return Ok(Target { daemon, pane: None, held: true });
    }

    target(window, daemon_id, pane_id)
}

fn new_terminal(cwd: &str, run: &str, name: &str, quiet: bool, parent: Option<Parent>) -> NewPane {
    NewPane {
        name: (!name.is_empty()).then(|| name.to_string()),
        quiet,
        show_in_sidebar: None,
        body: NewPaneBody::Terminal {
            cwd: (!cwd.is_empty()).then(|| Directory::Named(cwd.to_string())),
            run: (!run.is_empty()).then(|| run.to_string()),
            parent,
            prompt: None,
            typed: None,
        },
    }
}

/// The pane a split names as the new pane's parent, if it names one. Refused when no machine this
/// window follows holds it: a parent is written down for good, so a mistyped one is worth stopping
/// for rather than recording.
fn parent_of(split: &proto::SplitPane) -> Result<Option<Parent>, Box<Response>> {
    if split.parent.is_empty() {
        return Ok(None);
    }
    let parent = PaneId::new(&split.parent);
    session::parent(&parent).map(Some).ok_or_else(|| {
        Box::new(Response::failure(session::why_no_pane(
            &parent,
            "there was nothing for the new pane to be a helper of, and nothing was made",
        )))
    })
}

/// Asks one machine for a tab, starting where `from` is when nobody said where.
///
/// The keyboard follows whatever was asked for, except in a window that has nowhere else to
/// put it. `take_focus` is false so that an agent making panes does not drag somebody's cursor
/// around, and on a named machine that still holds: the keyboard is in a pane on another
/// machine and somebody is typing into it. In a window showing nothing there is no cursor to
/// drag and no other pane to leave it on, and honouring the flag there would show a pane
/// nobody can type into until they click it.
///
/// A hidden tab is taken by no window, so nothing follows it: there is nowhere for the keyboard
/// to be on it, even in a window showing nothing.
fn open_a_tab(
    window: WindowId,
    daemon: &DaemonId,
    from: Option<&PaneId>,
    keyboard: Keyboard,
    mut new: NewPane,
    hidden: bool,
) -> Response {
    if let NewPaneBody::Terminal { cwd, .. } = &mut new.body
        && cwd.is_none()
    {
        *cwd = from.and_then(|pane| session::cwd_of(daemon, pane)).map(Directory::Inherited);
    }
    let keyboard = if hidden {
        Keyboard::StaysPut
    } else if session::focused_daemon(window).is_none() {
        Keyboard::Follows
    } else {
        keyboard
    };
    let intent = BackendIntent::CreatePane {
        placement: PanePlacement::NewTab { tab: session::mint_tab(), hidden },
        new,
    };
    relayed(submit(window, daemon, &intent, keyboard))
}

/// The daemon a request means, given what it named.
///
/// Empty is the ordinary case rather than an omission: every menu item sends it, because a
/// menu item is about whatever is in front of the user. Only a window with nothing attached
/// has no answer, and that is the renderer check.
/// Boxed refusal, because a `Response` is large enough that returning one by value costs more
/// than the refusal it almost never is.
fn resolve_daemon(window: WindowId, daemon_id: &str) -> Result<DaemonId, Box<Response>> {
    if !daemon_id.is_empty() {
        return Ok(DaemonId::new(daemon_id));
    }
    session::focused_daemon(window).ok_or_else(|| {
        Box::new(Response::failure(
            "this window has no daemon its keyboard is on, so a request that named none had \
             nothing to act on. A window with nothing attached looks like this, and so does \
             one whose every region closed.",
        ))
    })
}

/// What Zeno should look like, as far as the config file said anything about it.
///
/// Absent throughout means the renderer's own default rather than one invented here. That is
/// the honest answer for every field: only the shell knows what a separator looks like on this
/// OS, only the machine knows what monospace fonts it has, and a palette written down in the
/// core would be a transcription of somebody else's rather than a decision.
fn read_appearance() -> Response {
    Response { payload: Some(response::Payload::Appearance(Box::new(appearance_message(true)))) }
}

/// Where the window should open, given the screens the shell found.
///
/// Read from the file rather than from the session, because this is asked during launch and the
/// session's own presentation is not restored until `OpenWindow`. One reader either way: the
/// restore uses the same function a moment later.
fn read_window_frame(window: WindowId, screens: &[proto::WindowRect]) -> Response {
    let presentation = session::saved_presentation(window);
    let screens: Vec<Frame> = screens.iter().copied().map(read_rect).collect();
    Response {
        payload: Some(response::Payload::WindowFrame(proto::WindowFrame {
            rect: presentation.frame.map(|frame| write_rect(frame.fitted(&screens))),
            full_screen: presentation.full_screen,
        })),
    }
}

fn read_rect(rect: proto::WindowRect) -> Frame {
    Frame { x: rect.x, y: rect.y, width: rect.width, height: rect.height }
}

fn read_display(display: proto::report_displays::Display) -> Display {
    let nowhere = Frame { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
    Display {
        id: display.id,
        name: display.name,
        frame: display.frame.map_or(nowhere, read_rect),
        visible_frame: display.visible_frame.map_or(nowhere, read_rect),
        scale: display.scale,
        primary: display.primary,
    }
}

fn write_rect(frame: Frame) -> proto::WindowRect {
    proto::WindowRect { x: frame.x, y: frame.y, width: frame.width, height: frame.height }
}

/// What the machine had to say about the font family the config named.
///
/// The shell looks it up because only a shell can, and the words are decided here because a
/// rule nobody can reach from a test is a rule that drifts (`zeno_core::font`).
fn report_font_family(report: &proto::ReportFontFamily) -> Response {
    // A lookup takes long enough for a second save to land while it is out, and the answer to
    // the older question would raise a problem about a family nobody has configured any more.
    // The reload that changed it reports again, so nothing is lost by ignoring this one.
    let configured = session::startup::appearance().font.family.unwrap_or_default();
    if configured != report.family {
        log::info(
            "font.report.stale",
            fields! {
                "reported" => report.family.clone(),
                "configured" => configured,
                "impact" => "nothing - the config changed while this lookup was out, and the \
                             read that changed it reports its own answer",
            },
        );
        return Response::ok();
    }

    let report = FontReport {
        family: report.family.clone(),
        found: report.found,
        monospaced: report.monospaced,
    };
    match font::problem(&report) {
        Some(problem) => {
            log::warn(
                "font.family.unusable",
                fields! {
                    "family" => report.family.clone(),
                    "found" => report.found,
                    "detail" => problem.detail.clone(),
                },
            );
            session::problems::raise_problem(&problem.key, problem.severity, &problem.detail);
        }
        None => session::problems::clear_problem(font::KEY, "usable"),
    }
    Response::ok()
}

/// What Zeno should look like, as the config file left it.
///
/// One builder for the read and the event, on the same terms as `bindings_message`.
fn appearance_message(bootstrap: bool) -> proto::Appearance {
    let appearance = session::startup::appearance();
    let color = |value: Option<config::Rgb>| value.map(|c| c.to_string()).unwrap_or_default();
    let chrome = |surface: config::ChromeSurface| {
        (surface != config::ChromeSurface::default()).then(|| proto::ChromeSurface {
            background: color(surface.background),
            raised: color(surface.raised),
            text: color(surface.text),
            dim_text: color(surface.dim_text),
            accent: color(surface.accent),
        })
    };

    proto::Appearance {
        font_family: appearance.font.family.unwrap_or_default(),
        font_size: appearance.font.size.unwrap_or_default(),

        background: color(appearance.colors.background),
        foreground: color(appearance.colors.foreground),
        cursor: color(appearance.colors.cursor),
        cursor_text: color(appearance.colors.cursor_text),
        selection_background: color(appearance.colors.selection_background),
        selection_foreground: color(appearance.colors.selection_foreground),
        bold: color(appearance.colors.bold),
        palette: appearance
            .colors
            .palette
            .map(|entries| entries.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),

        cursor_style: appearance.cursor.style.map(CursorStyle::as_str).unwrap_or_default().into(),
        cursor_blink: appearance.cursor.blink,
        pane_padding: appearance.pane_padding.map(u32::from),

        divider_color: color(appearance.colors.divider),
        focus_ring_color: color(appearance.colors.focus_ring),
        scroll_multiplier: session::startup::feel().scroll_multiplier,
        hide_pointer_while_typing: session::startup::feel().hide_pointer_while_typing,
        scrollback_bytes: Some(
            session::daemon_settings()
                .and_then(|settings| settings.scrollback_bytes)
                .unwrap_or(DEFAULT_SCROLLBACK_BYTES),
        ),
        agent_colors: Some(proto::AgentColors {
            working: color(appearance.colors.agents.working),
            blocked: color(appearance.colors.agents.blocked),
            stuck: color(appearance.colors.agents.stuck),
            waiting: color(appearance.colors.agents.waiting),
            done: color(appearance.colors.agents.done),
            idle: color(appearance.colors.agents.idle),
            unknown: color(appearance.colors.agents.unknown),
        }),
        context_empty_color: color(appearance.colors.context_empty),
        context_full_color: color(appearance.colors.context_full),
        sidebar_colors: chrome(appearance.chrome.sidebar),
        header_colors: chrome(appearance.chrome.header),
        surface_colors: chrome(appearance.chrome.surface),
        dark: appearance.dark,
        link_rules: session::link_rules::candidate(bootstrap),
    }
}

/// Moves the keyboard one tab along the window's tab order.
fn step_tab(window: WindowId, direction: &str) -> Response {
    match TabStep::parse(direction) {
        Some(direction) => answer(session::step_tab(window, direction)),
        None => Response::failure(format!(
            "the core does not know a tab step called {direction:?}, so the keyboard stayed \
             where it was. Only next and previous exist - tabs are a list rather than an \
             arrangement, so nothing is to the left of a tab. The shell builds this from a \
             fixed set, so this is a bug there."
        )),
    }
}

/// Moves the keyboard one row along the agent list.
fn step_in_roster(
    window: WindowId,
    step: &proto::FocusRosterRelative,
    pressed: Option<u64>,
    since: Option<u64>,
) -> Response {
    let direction = &step.direction;
    match TabStep::parse(direction) {
        Some(direction) => {
            match session::step_in_roster(window, direction, step.without_waiting, since) {
                Ok(Some(waits)) => focus_waits(&waits.daemon, &waits.pane, pressed),
                Ok(None) => Response::ok(),
                Err(refusal) => Response::failure(refusal),
            }
        }
        None => Response::failure(format!(
            "the core does not know a step along the agent list called {direction:?}, so the \
             keyboard stayed where it was. Only next and previous exist. The shell and the CLI \
             build this from a fixed set, so this is a bug there."
        )),
    }
}

/// Puts a pane somewhere else: beside another one, or in a tab of its own.
///
/// The two destinations are refused against each other here rather than resolved by precedence.
/// A request carrying both means two things and a request carrying neither means nothing, and a
/// rule that quietly picked one would make a caller's mistake look like a working command that
/// put the pane somewhere else.
fn arrange_pane(window: WindowId, arrange: &proto::ArrangePane) -> Response {
    let named = usize::from(arrange.new_tab)
        + usize::from(!arrange.onto_pane_id.is_empty())
        + usize::from(!arrange.tab_id.is_empty());
    if named > 1 {
        return Response::failure(
            "a pane was asked to move to more than one place at once, so nothing was \
             rearranged. Beside a pane, into a tab, and into a tab of its own are three \
             different places; ask for one of them.",
        );
    }
    let side = if arrange.side.is_empty() {
        None
    } else if arrange.onto_pane_id.is_empty() {
        return Response::failure(format!(
            "a pane was asked to move to the {:?} side of nothing, so nothing was rearranged. A \
             side is a side of the pane named as `onto`, and a tab has no sides; name the pane \
             to put this one beside, or drop the side.",
            arrange.side
        ));
    } else if let Some(side) = Side::parse(&arrange.side) {
        Some(side)
    } else {
        return Response::failure(format!(
            "the core does not know a side called {:?}, so nothing was rearranged. Only left, \
             right, up and down exist.",
            arrange.side
        ));
    };
    // The one destination that may cross machines, because it names a tab rather than a pane:
    // a Zeno tab is a grouping Zeno made, so a pane joining one from another machine moves
    // no process anywhere (MIP-2, stage four; Fencil: zeno-units-window-tab-pane).
    if !arrange.tab_id.is_empty() {
        // Empty means the pane the keyboard is on, on the same terms as a tab of its own below:
        // this names one pane, so there is a "the focused one" to fall back to.
        let target = match target(window, &arrange.daemon_id, &arrange.pane_id) {
            Ok(found) => found,
            Err(refusal) => return *refusal,
        };
        let Some(pane) = target.pane.clone() else {
            return nothing_to_act_on(window, &target.daemon);
        };
        return placed(
            session::move_pane_to_tab(window, &target.daemon, &pane, &TabId::new(&arrange.tab_id))
                .map(|()| Response::ok()),
            &target,
        );
    }
    if arrange.new_tab {
        // Empty means the pane the keyboard is on, the way it does everywhere else. It can
        // here and cannot below, and the difference is the destination rather than the verb:
        // this names one pane, so there is a "the focused one" to fall back to and a chord
        // and a menu item both mean exactly that.
        let target = match target(window, &arrange.daemon_id, &arrange.pane_id) {
            Ok(found) => found,
            Err(refusal) => return *refusal,
        };
        let Some(pane) = target.pane.clone() else {
            return nothing_to_act_on(window, &target.daemon);
        };
        let name = (!arrange.tab_name.is_empty()).then(|| arrange.tab_name.clone());
        return placed(
            session::move_pane_to_new_tab(window, &target.daemon, &pane, name)
                .map(|()| Response::ok()),
            &target,
        );
    }
    if arrange.pane_id.is_empty() || arrange.onto_pane_id.is_empty() {
        return Response::failure(
            "a pane was asked to move without naming both ends of the move, so nothing was \
             rearranged. Unlike most verbs here there is no 'the focused one' to fall back to: \
             a move onto another pane names two panes by definition, and whatever built this \
             request dropped one. `--new-tab` is the destination that names only the pane.",
        );
    }
    if arrange.pane_id == arrange.onto_pane_id {
        // Not a refusal. Dropping a row on itself is a gesture somebody makes by accident, and
        // telling them off for it would put a message in the log for a mistake with no cost.
        return Response::ok();
    }
    let pane = PaneId::new(&arrange.pane_id);
    // The daemon from the pane when nobody said, like every other request that names one. A
    // drag always says, because the row it started on knows; a CLI has only the two names, and
    // a name is meant to be a complete address.
    let Some(daemon) = pane_holder(&pane, &arrange.daemon_id) else {
        return no_pane_to_rearrange(&pane);
    };
    relayed(
        session::arrange_pane(window, &daemon, &pane, &PaneId::new(&arrange.onto_pane_id), side)
            .map(|()| Response::ok()),
    )
}

/// One wording for both destinations, since a name that resolves to nothing costs the same
/// either way.
fn no_pane_to_rearrange(pane: &PaneId) -> Response {
    Response::failure(session::why_no_pane(pane, "nothing was rearranged"))
}

/// Brings a named tab on screen, which is what clicking its caption means.
///
/// The daemon on the request is ignored, and that is not an oversight. A Zeno tab may hold
/// panes on more than one machine, so it does not belong to one; the name is Zeno's own and
/// unique across every attached machine, which is all the request needs. The tab itself is not
/// optional: unlike a pane, a tab has no "the focused one" to fall back to, and a request naming
/// neither is a caller that had a tab in hand and dropped it.
fn focus_tab(window: WindowId, tab_id: &str) -> Response {
    if tab_id.is_empty() {
        return Response::failure(
            "a tab was asked for without naming one, so the keyboard stayed where it was. \
             Unlike a pane, a tab has no 'the focused one' to fall back to - whatever built \
             this request had a tab in hand and dropped it.",
        );
    }
    answer(session::focus_tab(window, &TabId::new(tab_id)))
}

/// Which daemon a request about this pane goes to: the one it named, or the one holding the
/// pane.
///
/// The twin of [`holder_of`] below. Distinct from [`resolve_daemon`], which reads an empty
/// daemon as the focused region's - right for a request about whatever is in front of the
/// user, wrong for one that names a pane somewhere else.
fn pane_holder(pane: &PaneId, daemon_id: &str) -> Option<DaemonId> {
    if daemon_id.is_empty() {
        return session::daemon_holding(pane);
    }
    Some(DaemonId::new(daemon_id))
}

/// A watch that arrived through `dispatch` rather than on the command socket.
///
/// `dispatch` has one answer to give and a watch is a stream of them, so only the endpoint can
/// serve one - it routes a watch before it ever calls `dispatch`.
fn watch_without_a_socket() -> Response {
    Response::failure(
        "a watch was dispatched rather than sent on the command socket, and a dispatch answers \
         once, so nothing is being watched. A shell already gets every change to a pane's agent \
         as a PaneStateChanged event, so whatever sent this has a bug.",
    )
}

/// Starts watching agent states for a caller on the command socket, or says why it cannot.
///
/// Everything a watch is asked for is checked here, before anything is watched, so a caller that
/// named a pane nobody holds or a state that does not exist is refused at once rather than left
/// waiting on something that can never happen.
pub(crate) fn watch_panes(request: &proto::WatchPanes) -> Result<watch::Watch, Box<Response>> {
    let until = Until::parse(&request.until, request.context_at_least)
        .map_err(|refusal| Box::new(Response::failure(refusal)))?;

    // A watch is served by the endpoint and never passes through `handle`, so the names in it are
    // put in place of ids here instead.
    let mut pane_ids = request.pane_ids.clone();
    session::address(&mut pane_ids.iter_mut().collect::<Vec<_>>())
        .map_err(|ambiguous| Box::new(Response::failure(ambiguous)))?;

    let panes = if pane_ids.is_empty() {
        None
    } else {
        let mut keys = BTreeSet::new();
        for named in &pane_ids {
            let pane = PaneId::new(named);
            let Some(daemon) = session::daemon_holding(&pane) else {
                let why = session::why_no_pane(&pane, "there is nothing to watch");
                return Err(Box::new(Response::failure(why)));
            };
            session::require_state(&daemon, &pane)
                .map_err(|why| Box::new(Response::failure(why)))?;
            keys.insert(PaneKey::new(&daemon, &pane));
        }
        Some(keys)
    };

    Ok(watch::start(panes, until, request.layout))
}

/// Which daemon a request about this tab goes to: the one it named, or the one holding the tab.
fn holder_of(tab: &TabId, daemon_id: &str) -> Option<DaemonId> {
    if daemon_id.is_empty() {
        return session::daemon_holding_tab(tab);
    }
    Some(DaemonId::new(daemon_id))
}

/// Why a tab name went nowhere.
///
/// Whoever said this name is talking about a tab that is not there. Refused here rather than
/// sent to whichever daemon happens to be focused, whose refusal would be about a machine the
/// tab was never on. herdr, the daemon Zeno ran first, did worse: it ignored a `tab_id` it did
/// not recognize and acted on what it had focused instead, so a hopeful send moved or renamed
/// somebody else's tab and reported success.
fn no_such_tab(tab: &TabId, verb: &str) -> Response {
    Response::failure(format!(
        "no daemon this window is following holds a tab called {tab}, so nothing was {verb}. \
         Either it closed while this was in flight, or the name came from an older window - \
         `zeno window` lists the tabs this one has."
    ))
}

/// Goes to the pane at a place in the window's pane order, counting from one.
fn focus_pane_at(window: WindowId, place: u32) -> Response {
    match counted_from_one(place, "a pane was asked for at place") {
        Ok(place) => answer(session::focus_pane_at(window, place)),
        Err(refusal) => *refusal,
    }
}

/// Does what one of ⌘1 to ⌘9 does.
fn press_numbered_chord(window: WindowId, press: u32) -> Response {
    match counted_from_one(press, "a numbered chord was pressed as") {
        Ok(press) => answer(session::press_numbered_chord(window, press)),
        Err(refusal) => *refusal,
    }
}

/// A number that counts from one, as an index, or the refusal for one no roster could have
/// handed out. `asked` says what the number was, for the refusal's first words.
fn counted_from_one(number: u32, asked: &str) -> Result<usize, Box<Response>> {
    let Ok(number) = usize::try_from(number) else {
        return Err(Box::new(Response::failure(format!(
            "{asked} {number}, which does not fit this machine's index type. Nothing moved. \
             Numbers come from the roster and no window holds that many panes, so this is a \
             bug in whatever built the request."
        ))));
    };
    if number == 0 {
        return Err(Box::new(Response::failure(format!(
            "{asked} zero, so the keyboard stayed where it was. These count from one, the way \
             the sidebar numbers rows and the way ⌘1 reads - so whatever built this has an \
             off-by-one."
        ))));
    }
    Ok(number)
}

/// What `focus_asking` would go to now, without going there.
fn read_asking() -> Response {
    let asking = match session::most_urgent_asking() {
        Some(Asker::Pane(pane)) => proto::Asking {
            daemon_id: pane.daemon.to_string(),
            pane_id: pane.pane.to_string(),
            ..proto::Asking::default()
        },
        Some(Asker::Group(group)) => proto::Asking {
            daemon_id: group.daemon.to_string(),
            group: group.group,
            ..proto::Asking::default()
        },
        None => proto::Asking::default(),
    };
    Response { payload: Some(response::Payload::Asking(asking)) }
}

/// Goes to what is most urgently asking for somebody, the way clicking its banner does, and
/// says which: a pane, or a group where a message waits for the human, whose conversation it
/// shows. Nothing asking is an answer naming nothing rather than a refusal: nothing failed.
fn focus_asking(window: WindowId, since: Option<u64>) -> Response {
    let went = match session::most_urgent_asking() {
        Some(Asker::Pane(pane)) => {
            if let Err(refusal) =
                session::focus_unless_moved(window, &pane.daemon, &pane.pane, since)
            {
                return relayed(Err(refusal));
            }
            proto::Asking {
                daemon_id: pane.daemon.to_string(),
                pane_id: pane.pane.to_string(),
                ..proto::Asking::default()
            }
        }
        Some(Asker::Group(group)) => {
            let daemon = group.daemon.to_string();
            let opened =
                session::conversation::show(window, &daemon, &group.group, "", "", "", since);
            if !matches!(opened.payload, Some(response::Payload::Opened(_))) {
                return opened;
            }
            proto::Asking { daemon_id: daemon, group: group.group, ..proto::Asking::default() }
        }
        None => proto::Asking::default(),
    };
    Response { payload: Some(response::Payload::Asking(went)) }
}

/// What a focus sent `without_waiting` answers for a pane it would have to wait on its daemon to
/// reach, with the count of moves by hand that includes it.
fn focus_waits(daemon: &DaemonId, pane: &PaneId, pressed: Option<u64>) -> Response {
    Response {
        payload: Some(response::Payload::FocusWaits(proto::FocusWaits {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            keyboard_unless_moved_since: pressed.unwrap_or_else(session::keyboard_moves_by_hand),
        })),
    }
}

fn focus_history(window: WindowId, forward: bool) -> Response {
    match session::walk_focus(window, forward) {
        Ok(went) => Response {
            payload: Some(response::Payload::Went(went.map_or_else(
                proto::Went::default,
                |pane| proto::Went {
                    daemon_id: pane.daemon.to_string(),
                    pane_id: pane.pane.to_string(),
                },
            ))),
        },
        Err(refusal) => relayed(Err(refusal)),
    }
}

/// What the tab an upgrade runs in is called.
const UPGRADE_TAB: &str = "⬆️ Upgrade Zeno";

/// Runs the shell's upgrade line in a new tab on this machine's daemon, with the keyboard on it.
///
/// This machine's, whichever machine the asking pane is on: it is this machine's app being
/// upgraded, and the pane has to be one the upgrade quitting the app leaves running. Always a new
/// tab, since one left from an earlier upgrade has finished; two at once are the installer's to
/// refuse.
///
/// The tab carries the name and the pane does not: an earlier upgrade's pane outlives the app it
/// upgraded, and a daemon refuses a pane a name another live pane holds, where tabs may share one.
fn upgrade(window: WindowId, run_in_calling_pane: bool, from_pane: &str) -> Response {
    let command = match session::startup::upgrade() {
        Upgrade::Run(command) => format!("{command} --track {}", session::release_track().name()),
        Upgrade::Refused(why) => return Response::failure(why),
        Upgrade::Unknown => {
            return Response::failure(
                "Zeno was not upgraded: the app that started this window named no way to \
                 upgrade itself. Only the packaged macOS release carries the release installer; \
                 any other build is upgraded the way it was installed.",
            );
        }
    };
    if run_in_calling_pane
        && !from_pane.is_empty()
        && session::daemon_holding(&PaneId::new(from_pane))
            .is_some_and(|daemon| session::same_machine(None, &daemon))
    {
        return Response {
            payload: Some(response::Payload::UpgradeCommand(proto::UpgradeCommand { command })),
        };
    }
    let Some(daemon) = session::first_local_daemon(window) else {
        return Response::failure(
            "Zeno was not upgraded: this window is attached to no daemon on this machine, and \
             the upgrade has to run in a pane there, because it quits the app and a pane on \
             this machine's daemon is what keeps running while it does. Attach one with a \
             [[daemon]] block that has no host.",
        );
    };
    let new = new_terminal("", &command, "", false, None);
    let response = open_a_tab(window, &daemon, None, Keyboard::Follows, new, false);
    if let Some(response::Payload::Made(made)) = &response.payload
        && let Some(tab) = session::tab_of(&daemon, &PaneId::new(&made.pane_id))
        && let Err(refusal) = session::rename_tab(window, &tab, Some(UPGRADE_TAB))
    {
        log::warn(
            "upgrade.tab.unnamed",
            fields! {
                "tab" => tab.to_string(),
                "reason" => refusal.to_string(),
                "impact" => "the upgrade runs, in a tab captioned like any other",
            },
        );
    }
    response
}

/// Asks the daemon that listed a group to do `asked` to it as the human: the sidebar's verbs on
/// a group row, which are the `zeno msg` verbs the human's own shell would run.
fn as_human_in(daemon: &str, group: &str, done: &str, asked: Asked) -> Response {
    if daemon.is_empty() || group.is_empty() {
        return Response::failure(format!(
            "a request about a message group named no daemon or no group (daemon {daemon:?}, \
             group {group:?}), so no group was {done}. The shell takes both from the row it \
             lists, so this is a bug there."
        ));
    }
    relayed(session::ask_as_human(&DaemonId::new(daemon), asked).map(|()| Response::ok()))
}

/// Asks a daemon for a change, and says what came of it.
///
/// A request that made a pane answers with which, because that is the one fact about what just
/// happened that a caller cannot get any other way: a script's next line names that pane, and
/// its name was minted inside this call. Everything else about the change arrives as a view.
/// Asks, and shapes the answer - leaving the refusal's kind intact for [`placed`].
fn submit(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
    keyboard: Keyboard,
) -> Result<Response, Refusal> {
    session::submit(window, daemon, intent, keyboard).map(made_or_ok)
}

fn made_or_ok(outcome: Outcome) -> Response {
    match outcome.created {
        Some(pane) => Response {
            payload: Some(response::Payload::Made(proto::Made {
                pane_id: pane.to_string(),
                callsign: outcome.callsign.unwrap_or_default(),
                note: String::new(),
            })),
        },
        None => Response::ok(),
    }
}

/// The answer to a verb the core carries out alone - a focus, a step, a font size - which asks no
/// daemon anything, so its refusal is the core's own reason and says nothing about a daemon.
fn answer(outcome: Result<(), String>) -> Response {
    match outcome {
        Ok(()) => Response::ok(),
        Err(refusal) => Response::failure(refusal),
    }
}

fn refused(detail: &str) -> Response {
    Response::failure(daemon_refusal_reason(detail))
}

fn daemon_refusal_reason(detail: &str) -> String {
    format!("the daemon did not make that change: {detail}")
}

/// A change the daemon was asked for and never answered about.
///
/// Worded so that nobody reads it as a refusal, because the one thing a caller must not do with
/// it is what a refusal invites: send the request again.
fn unanswered(detail: &str, made: Option<&PaneId>) -> Response {
    let Some(pane) = made else {
        return Response::unanswered(format!(
            "the daemon was asked for that change and never said what came of it ({detail}), so \
             it may well have happened. If it did, the window shows it once the daemon's own \
             event arrives. Asking again may do it twice: `zeno window` says what the session \
             holds now, and `zeno pane read` what a pane has on it."
        ));
    };
    let mut response =
        Response::unanswered(zeno_core::making::may_have_made(&pane.to_string(), detail));
    if let Some(response::Payload::Unanswered(unanswered)) = response.payload.as_mut() {
        unanswered.pane_id = pane.to_string();
    }
    response
}

/// Opens the window onto whatever the daemons hold, which is what a bare `zeno` asks for.
fn open_window(window: WindowId, open: &proto::OpenWindow) -> Response {
    // Answered with the window's name however it came to be open, because that name is how the
    // shell tells this window's events from another's.
    let opening = match session::lifecycle::window_to_open(
        window,
        &open.state_path,
        &open.show,
        &open.daemon,
        &open.tab,
    ) {
        session::lifecycle::Opening::AlreadyOpen(open) => return opened(open),
        session::lifecycle::Opening::Unopened(opening)
        | session::lifecycle::Opening::Added(opening) => opening,
    };
    match session::lifecycle::open(opening) {
        Ok(()) => opened(opening),
        Err(detail) => Response::failure(format!(
            "{} This window has no session behind it, so it renders nothing and \
             ignores the keyboard.",
            ended(&detail)
        )),
    }
}

/// The answer naming the window an `OpenWindow` opened.
fn opened(window: WindowId) -> Response {
    Response {
        payload: Some(response::Payload::Opened(proto::Opened {
            window: session::window_name(window),
            ..Default::default()
        })),
    }
}

/// Asks the shell for a window, for somebody outside the app: `zeno window new` and `reopen`.
///
/// The shell makes windows, so this only asks; the caller watches `ReadWindow` for the window to
/// appear. Another install's app is refused, because its windows follow another daemon and a tab
/// from this install's could never be shown in one.
fn ask_for_window(ask: &proto::AskForWindow) -> Response {
    if ask.install != zeno_daemon_proto::install::INSTALL {
        return Response::failure(format!(
            "this Zeno is the install {}, and the request came from the install {}, so no \
             window was opened: a window of this app follows this install's daemon, and could \
             show none of the other one's tabs. Run the `zeno` that belongs to the app you \
             mean, or let it start its own.",
            zeno_daemon_proto::install::INSTALL,
            if ask.install.is_empty() { "(unnamed)" } else { &ask.install }
        ));
    }
    if let Some(refusal) = session::cannot_open_onto(&ask.daemon, &ask.tab) {
        return Response::failure(refusal);
    }
    // With no window open there is nowhere to go yet: the shell opens one, and it goes there as
    // it opens.
    let goes_now = ask.any && !ask.show.is_empty() && session::a_window_is_open();
    let went = if goes_now {
        // Going to a pane or a tab is going to the window holding it, which the ordinary focus
        // path finds and brings forward; the app is then brought forward as well, since the
        // launch that asked was in front.
        handle(Request::new(session::going_to(&ask.show)), Origin::Socket)
    } else {
        Response::ok()
    };
    session::ask_for_window(ask, goes_now);
    match went.payload {
        // Said rather than swallowed: a launch told it had handed over would exit as though the
        // pane it named were on screen.
        Some(response::Payload::Failure(failure)) => Response::failure(format!(
            "the Zeno already running could not go to {}, so it only came forward: {}",
            ask.show, failure.reason
        )),
        _ => Response::ok(),
    }
}

/// Makes this process the app of its install, or hands the launch to the one that is.
fn claim_app(claim: proto::ClaimApp) -> Response {
    match crate::app_lock::claim(
        &claim.home,
        &claim.command_socket_path,
        claim.ask.unwrap_or_default(),
        claim.alone,
    ) {
        Ok(crate::app_lock::Claim::Claimed { state }) => {
            session::machine_links::remember_in(state.as_deref());
            Response {
                payload: Some(response::Payload::AppClaim(proto::AppClaim {
                    claimed: true,
                    state_directory: state
                        .map(|state| state.display().to_string())
                        .unwrap_or_default(),
                })),
            }
        }
        Ok(crate::app_lock::Claim::HandedOver) => Response {
            payload: Some(response::Payload::AppClaim(proto::AppClaim {
                claimed: false,
                state_directory: String::new(),
            })),
        },
        Err(reason) => Response::failure(reason),
    }
}

fn list_actions(window: WindowId) -> Response {
    Response {
        payload: Some(response::Payload::Actions(proto::ActionsList {
            actions: session::catalog_actions(window),
        })),
    }
}

/// Runs a `core.` action a program asked `daemon` for, as `zeno action run` from outside any
/// pane would: in the window holding its pane, else the one in front, and without taking the
/// window out of a conversation. Answers the daemon with what came of it.
pub(crate) fn run_for_program(
    daemon: &DaemonId,
    asked: zeno_daemon_client::control::CoreActionAsked,
) {
    use zeno_daemon_proto::CoreActionEnding as Ending;

    if let Some(window) = asked.ask.close_window.clone() {
        return session::lifecycle::close_for_workspace(daemon, &WindowName::new(window), asked);
    }
    let action = asked.ask.action.clone();
    if !action.starts_with("core.") {
        let reason = format!("{action} is not one of Zeno's own actions; nothing was run");
        return asked.answer(Ending::Refused, reason, String::new());
    }
    if !session::has_open_window() && action != "core.toggle_quick_terminal" {
        let reason = format!("this Zeno has no window open to run {action} in; nothing was run");
        return asked.answer(Ending::NoWindow, reason, String::new());
    }
    let request = Request {
        payload: Some(request::Payload::RunAction(proto::RunAction {
            action,
            args_json: asked.ask.args_json.clone(),
            pane: asked.ask.pane.clone().unwrap_or_default(),
            daemon_id: daemon.to_string(),
            ..proto::RunAction::default()
        })),
        ..Request::default()
    };
    match handle(request, Origin::Socket).payload {
        Some(response::Payload::Failure(failure)) => {
            asked.answer(Ending::Refused, failure.reason, String::new());
        }
        Some(response::Payload::Unanswered(unanswered)) => {
            asked.answer(Ending::Unanswered, unanswered.reason, String::new());
        }
        Some(response::Payload::Ok(ok)) => asked.answer(Ending::Ran, String::new(), ok.note),
        // What `zeno action run` prints for each, so a program learns the pane a split made.
        Some(response::Payload::Made(made)) => {
            let made = if made.callsign.is_empty() { made.pane_id } else { made.callsign };
            asked.answer(Ending::Ran, String::new(), made);
        }
        Some(response::Payload::Asking(went)) => {
            asked.answer(Ending::Ran, String::new(), went.pane_id);
        }
        Some(response::Payload::Went(went)) => {
            asked.answer(Ending::Ran, String::new(), went.pane_id);
        }
        _ => asked.answer(Ending::Ran, String::new(), String::new()),
    }
}

fn run_action(window: WindowId, asked: &proto::RunAction) -> Response {
    if asked.action.starts_with("core.") {
        return run_core_action(window, asked);
    }
    run_plugin_action(window, asked, false, None)
}

/// The tab holding the pane an action was run about, or empty, which means the one the keyboard is
/// in, when it named none. A pane nobody holds is refused rather than read as none, since that
/// would act on a tab nobody named.
fn tab_acted_on(typed: &str) -> Result<String, String> {
    if typed.is_empty() {
        return Ok(String::new());
    }
    let mut pane = typed.to_string();
    session::address(&mut [&mut pane])?;
    session::tab_of_pane(&PaneId::new(&pane)).map(|tab| tab.to_string()).ok_or_else(|| {
        session::why_no_pane(
            &PaneId::new(typed),
            "there is no tab to act on and nothing was changed",
        )
    })
}

// One match arm per core action: splitting into helpers would keep the same length with the
// correspondence broken up.
#[allow(clippy::too_many_lines)]
fn run_core_action(window: WindowId, asked: &proto::RunAction) -> Response {
    let Some(action) = Action::parse_catalog(&asked.action) else {
        return Response::failure(format!(
            "unknown action {}; `zeno action list` lists available actions",
            asked.action
        ));
    };
    if !action.runs_in_core() {
        return Response::failure(format!(
            "needs_window: {} runs through the window's menu",
            asked.action
        ));
    }
    let pane_id = asked.pane.clone();
    let daemon_id = asked.daemon_id.clone();
    let machine = match action.split_machine_from_json(&asked.args_json) {
        Ok(machine) => machine.unwrap_or_default(),
        Err(why) => return Response::failure(why),
    };
    let split = |side: &str| {
        request::Payload::SplitPane(proto::SplitPane {
            daemon_id: daemon_id.clone(),
            pane_id: pane_id.clone(),
            side: side.to_string(),
            new_pane_daemon_id: machine.clone(),
            ..proto::SplitPane::default()
        })
    };
    let focus_rel = |direction: &str| {
        request::Payload::FocusRelative(proto::FocusRelative { direction: direction.to_string() })
    };
    let resize = |direction: &str| {
        request::Payload::ResizePane(proto::ResizePane {
            daemon_id: daemon_id.clone(),
            pane_id: pane_id.clone(),
            direction: direction.to_string(),
            ..proto::ResizePane::default()
        })
    };
    let floating = |change: proto::set_floating_pane::Change| {
        request::Payload::SetFloatingPane(proto::SetFloatingPane {
            daemon_id: daemon_id.clone(),
            pane_id: pane_id.clone(),
            tab_id: String::new(),
            change: Some(change),
        })
    };
    let mut payload = match action {
        Action::NewTab => request::Payload::CreateTab(proto::CreateTab {
            daemon_id,
            ..proto::CreateTab::default()
        }),
        Action::NextTab => request::Payload::FocusTabRelative(proto::FocusTabRelative {
            direction: "next".to_string(),
        }),
        Action::PreviousTab => request::Payload::FocusTabRelative(proto::FocusTabRelative {
            direction: "previous".to_string(),
        }),
        Action::CloseTab | Action::HideTab => {
            let tab_id = match tab_acted_on(&pane_id) {
                Ok(tab) => tab,
                Err(refusal) => return Response::failure(refusal),
            };
            if action == Action::HideTab {
                request::Payload::HideTab(proto::HideTab { tab_id })
            } else {
                request::Payload::CloseTab(proto::CloseTab { tab_id, ..Default::default() })
            }
        }
        Action::SplitRight => split("right"),
        Action::SplitDown => split("down"),
        Action::SplitLeft => split("left"),
        Action::SplitUp => split("up"),
        Action::NewFloatingPane => request::Payload::SplitPane(proto::SplitPane {
            daemon_id,
            pane_id,
            floating: Some(proto::CenteredFloat::default()),
            ..proto::SplitPane::default()
        }),
        Action::FloatPane => {
            floating(proto::set_floating_pane::Change::Float(proto::CenteredFloat::default()))
        }
        Action::TilePane => {
            floating(proto::set_floating_pane::Change::Tile(proto::set_floating_pane::Tile {}))
        }
        Action::FloatPaneInWindow => {
            let place = place_over_window(window, &daemon_id, &pane_id);
            request::Payload::SetWindowFloat(proto::SetWindowFloat {
                daemon_id,
                pane_id,
                change: Some(proto::set_window_float::Change::Float(place)),
            })
        }
        Action::MinimizeFloatingPane => floating(proto::set_floating_pane::Change::Minimized(true)),
        Action::RestoreFloatingPane => floating(proto::set_floating_pane::Change::Minimized(false)),
        Action::RaiseFloatingPane => floating(proto::set_floating_pane::Change::StackPosition(
            proto::StackPosition::Front.into(),
        )),
        Action::LowerFloatingPane => floating(proto::set_floating_pane::Change::StackPosition(
            proto::StackPosition::Back.into(),
        )),
        Action::CompactPane => request::Payload::CompactPane(proto::CompactPane {
            daemon_id,
            pane_id,
            ..proto::CompactPane::default()
        }),
        Action::ClearPane => request::Payload::ClearAgent(proto::ClearAgent {
            daemon_id,
            pane_id,
            ..proto::ClearAgent::default()
        }),
        Action::RestartAgent => request::Payload::RestartAgent(proto::RestartAgent {
            daemon_id,
            pane_id,
            ..proto::RestartAgent::default()
        }),
        Action::RestartPaneType | Action::StartPaneTypeOver => {
            request::Payload::RestartType(proto::RestartType {
                daemon_id,
                pane_id,
                start_over: action == Action::StartPaneTypeOver,
            })
        }
        Action::MarkUnread => {
            request::Payload::MarkUnread(proto::MarkUnread { daemon_id, pane_id })
        }
        Action::MovePaneToNewTab => request::Payload::ArrangePane(proto::ArrangePane {
            daemon_id,
            pane_id,
            new_tab: true,
            ..proto::ArrangePane::default()
        }),
        Action::HidePane => request::Payload::HidePane(proto::HidePane { daemon_id, pane_id }),
        Action::QuietPane => request::Payload::QuietPane(proto::QuietPane {
            daemon_id,
            pane_id,
            ..proto::QuietPane::default()
        }),
        Action::ClosePane => request::Payload::ClosePane(proto::ClosePane {
            daemon_id,
            pane_id,
            ..Default::default()
        }),
        Action::ReopenPane => request::Payload::ReopenPane(proto::ReopenPane::default()),
        Action::NextPane => focus_rel("next"),
        Action::NextInRoster => request::Payload::FocusRosterRelative(proto::FocusRosterRelative {
            direction: "next".to_string(),
            ..proto::FocusRosterRelative::default()
        }),
        Action::PreviousInRoster => {
            request::Payload::FocusRosterRelative(proto::FocusRosterRelative {
                direction: "previous".to_string(),
                ..proto::FocusRosterRelative::default()
            })
        }
        Action::PreviousPane => focus_rel("previous"),
        Action::FocusLeft => focus_rel("left"),
        Action::FocusRight => focus_rel("right"),
        Action::FocusUp => focus_rel("up"),
        Action::FocusDown => focus_rel("down"),
        Action::FocusAsking => request::Payload::FocusAsking(proto::FocusAsking {}),
        Action::FocusBack => request::Payload::FocusHistory(proto::FocusHistory { forward: false }),
        Action::FocusForward => {
            request::Payload::FocusHistory(proto::FocusHistory { forward: true })
        }
        Action::ResizeLeft => resize("left"),
        Action::ResizeRight => resize("right"),
        Action::ResizeUp => resize("up"),
        Action::ResizeDown => resize("down"),
        Action::CloseConversation if session::zoom::clear_selection(window) => {
            return Response::ok();
        }
        Action::CloseConversation => {
            request::Payload::CloseConversation(proto::CloseConversation {
                daemon_id,
                pane_id,
                group: String::new(),
            })
        }
        Action::Zoom => {
            let selected = session::zoom::selection(window);
            if selected.is_empty() {
                return zoom_pane(
                    window,
                    &proto::ZoomPane { daemon_id, pane_id, ..Default::default() },
                );
            }
            let response = zoom_pane(
                window,
                &proto::ZoomPane {
                    pane_id,
                    pane_ids: selected.iter().map(ToString::to_string).collect(),
                    mode: proto::ZoomMode::Set.into(),
                    ..Default::default()
                },
            );
            if is_ok(&response) {
                session::zoom::clear_selection(window);
            }
            return response;
        }
        Action::AddPaneToZoom | Action::RemovePaneFromZoom | Action::UnzoomTab => {
            let mode = match action {
                Action::AddPaneToZoom => proto::ZoomMode::Add,
                Action::RemovePaneFromZoom => proto::ZoomMode::Remove,
                _ => proto::ZoomMode::Clear,
            };
            request::Payload::ZoomPane(proto::ZoomPane {
                daemon_id,
                pane_id,
                mode: mode.into(),
                ..Default::default()
            })
        }
        Action::EqualizePanes => request::Payload::EqualizePanes(proto::EqualizePanes {
            daemon_id,
            pane_id,
            ..proto::EqualizePanes::default()
        }),
        Action::CopyMode => request::Payload::CopyMode(proto::CopyMode { daemon_id, pane_id }),
        Action::ToggleSidebar => request::Payload::ToggleSidebar(proto::ToggleSidebar {}),
        Action::ToggleQuickTerminal => {
            request::Payload::SetQuickTerminal(proto::SetQuickTerminal::default())
        }
        Action::ReloadConfig => request::Payload::ReloadConfig(proto::ReloadConfig::default()),
        Action::CanvasFocusUrl
        | Action::CanvasReload
        | Action::CanvasBack
        | Action::CanvasForward => {
            let step = match action {
                Action::CanvasFocusUrl => proto::CanvasStep::FocusUrl,
                Action::CanvasReload => proto::CanvasStep::Reload,
                Action::CanvasBack => proto::CanvasStep::Back,
                _ => proto::CanvasStep::Forward,
            };
            request::Payload::CanvasNavigate(proto::CanvasNavigate {
                daemon_id,
                pane_id,
                step: step.into(),
            })
        }
        Action::ReconnectSsh => {
            let of_pane = session::locate(&PaneId::new(&pane_id)).map(|(daemon, _)| daemon);
            request::Payload::ReconnectSsh(proto::ReconnectSsh {
                daemon_id: of_pane.map_or(daemon_id, |daemon| daemon.to_string()),
            })
        }
        _ => {
            return Response::failure(format!(
                "needs_window: {} runs through the window's menu",
                asked.action
            ));
        }
    };
    if let Err(refusal) = session::address_panes(&mut payload) {
        return Response::failure(refusal);
    }
    route(window, payload, &asked.pane, None)
}

fn run_plugin_action(
    window: WindowId,
    asked: &proto::RunAction,
    program: bool,
    caller_pane: Option<&PaneId>,
) -> Response {
    match session::run_plugin_action(window, asked, program, caller_pane) {
        Ok((daemon, mut step)) => {
            if let PluginActionStep::Done(outcome) = &mut step
                && !program
                && asked.daemon_id.is_empty()
            {
                name_the_binding(asked, &mut outcome.stderr);
            }
            plugin_action_stepped(&daemon, step).unwrap_or_else(Response::failure)
        }
        Err(refusal) => plugin_action_refused(refusal),
    }
}

/// Points a refusal of the arguments a key gave at the binding that gave them, in place of the
/// command that would run the action with others.
fn name_the_binding(asked: &proto::RunAction, refusal: &mut String) {
    let bindings = session::startup::bindings();
    let with_arguments = bindings
        .argument_bindings()
        .iter()
        .find(|binding| binding.action == asked.action && binding.args_json() == asked.args_json)
        .map(|binding| binding.chord);
    let chord = with_arguments.or_else(|| {
        let mut bare = bindings.plugins().filter(|_| asked.args_json.is_empty());
        bare.find(|(action, _)| *action == asked.action).map(|(_, chord)| chord)
    });
    let advice = zeno_core::plugin_action::run_with_arguments(&asked.action);
    if let Some(chord) = chord
        && let Some(why) = refusal.strip_suffix(&advice)
    {
        *refusal = format!("{why}\n\nFix the `{chord}` binding in config.toml.");
    }
}

fn answer_plugin_prompt(answered: proto::AnswerPluginPrompt) -> Response {
    use zeno_core::intent::PluginAnswer;
    use zeno_core::plugin_prompt::PluginReply;

    let daemon = DaemonId::new(&answered.daemon_id);
    let answer = match answered.answer {
        _ if answered.window_closed => PluginAnswer::WindowClosed,
        typed if answered.confirmed => {
            PluginAnswer::Given(PluginReply::Confirmed { typed: typed.unwrap_or_default() })
        }
        Some(text) => PluginAnswer::Given(PluginReply::Text(text)),
        None => match answered.picked {
            Some(picked) => PluginAnswer::Given(PluginReply::Picked(picked.ids)),
            None => PluginAnswer::Dismissed,
        },
    };
    match session::answer_plugin_prompt(&daemon, answered.id, answer) {
        Ok(step) => plugin_action_stepped(&daemon, step).unwrap_or_else(Response::failure),
        Err(Refusal::Unanswered { detail, .. }) => Response::unanswered(detail),
        Err(refusal) => Response {
            payload: Some(response::Payload::PluginAnswerUndelivered(
                proto::PluginAnswerUndelivered { reason: refusal.to_string() },
            )),
        },
    }
}

/// Runs Lua a program gave on a daemon this window is attached to, once or as an ephemeral
/// plugin.
fn run_lua(window: WindowId, run: proto::RunLua) -> Response {
    use zeno_core::intent::{LuaScript, LuaWatch};

    let (daemon, channel) = match session::lua_backend(window, &run.daemon_id) {
        Ok(found) => found,
        Err(refusal) => return plugin_action_refused(refusal),
    };
    let answered = match run.watch {
        Some(watch) => channel
            .watch_lua(&LuaWatch {
                name: watch.name,
                source: run.source,
                owner_pane: watch.owner_pane,
                ttl_ms: watch.ttl_ms,
            })
            .map(|watched| {
                response::Payload::LuaWatched(proto::LuaWatched {
                    name: watched.name,
                    daemon_id: daemon.to_string(),
                    owner_pane: watched.owner_pane,
                    expires_at_ms: watched.expires_at_ms,
                })
            }),
        None => channel
            .run_lua(&LuaScript {
                source: run.source,
                chunk_name: run.chunk_name,
                pane: run.pane,
                timeout_ms: run.timeout_ms,
                json: run.json,
            })
            .map(|ran| {
                response::Payload::LuaRan(proto::LuaRan {
                    stdout: ran.stdout,
                    stderr: ran.stderr,
                    exit: ran.exit,
                    json: ran.json,
                })
            }),
    };
    match answered {
        Ok(payload) => Response { payload: Some(payload) },
        Err(refusal) => plugin_action_refused(refusal),
    }
}

/// A plugin's action that finished or asked the person, as the window is told it. Why, for one
/// that failed.
fn plugin_action_stepped(daemon: &DaemonId, step: PluginActionStep) -> Result<Response, String> {
    match step {
        PluginActionStep::Done(outcome) if outcome.exit == 0 => Ok(Response {
            payload: Some(response::Payload::Ok(proto::Ok {
                note: outcome.stdout,
                result_json: outcome.json,
            })),
        }),
        PluginActionStep::Done(outcome) if outcome.stderr.is_empty() => {
            Err(format!("The action exited with status {}.", outcome.exit))
        }
        PluginActionStep::Done(outcome) => Err(outcome.stderr),
        PluginActionStep::Asks(prompt) => Ok(Response {
            payload: Some(response::Payload::PluginPrompt(plugin_prompt_message(daemon, prompt))),
        }),
    }
}

/// A question as the window is told it.
pub(crate) fn plugin_prompt_message(
    daemon: &DaemonId,
    prompt: PluginPrompt,
) -> proto::PluginPrompt {
    use proto::plugin_prompt::Asks;
    use zeno_core::plugin_prompt::PluginAsks;

    let asks = match prompt.asks {
        PluginAsks::Pick(pick) => Asks::Pick(crate::omni_bar::pick_message(pick)),
        PluginAsks::Input { placeholder } => Asks::Input(proto::PluginInput { placeholder }),
        PluginAsks::Confirm(confirm) => Asks::Confirm(proto::PluginConfirm {
            return_confirms: confirm.return_confirms(),
            body: confirm
                .markdown
                .map(|text| convert::markdown(&zeno_core::markdown::parse(&text)))
                .unwrap_or_default(),
            label: confirm.label,
            tone: session::overlays::tone_message(confirm.tone).into(),
            type_to_confirm: confirm.type_to_confirm.unwrap_or_default(),
        }),
    };
    proto::PluginPrompt {
        daemon_id: daemon.to_string(),
        id: prompt.id,
        plugin: prompt.plugin,
        title: prompt.title,
        asks: Some(asks),
    }
}

fn plugin_action_refused(refusal: Refusal) -> Response {
    match refusal {
        Refusal::Unanswered { detail, .. } => Response::unanswered(detail),
        refusal => Response::failure(refusal.to_string()),
    }
}

/// Every action and the chord asking for it, for a shell to build a menu from.
///
/// Answered from the config rather than from a table in the shell, which is what makes
/// rebinding one thing: a file that moves `split_right` moves the menu item, and on macOS the
/// menu item is the binding.
fn read_bindings() -> Response {
    Response { payload: Some(response::Payload::Bindings(bindings_message())) }
}

/// What this window is showing, what it holds that it is not showing, and how its agents are.
///
/// The read that makes the endpoint worth having. An agent driving a window has no eyes: it can
/// split a pane and start something in it, and without this it can never learn whether either
/// happened. The same four messages the shell is sent as events, from the same builders.
fn read_window(window: WindowId, layout: bool) -> Response {
    let now = session::window(window, layout);
    let (layouts, grids) = laid_out(&now);
    let parent_callsigns = parent_callsigns(&now);
    let colors = session::startup::machine_colors();
    Response {
        payload: Some(response::Payload::Window(proto::Window {
            view: Some(Box::new(convert::view(&now.view))),
            arranged_tree: now.arranged_tree.as_ref().map(convert::tree).map(Box::new),
            roster: Some(convert::roster(&now.roster, &now.numbering, &colors)),
            panes: now.agents.iter().map(convert::pane_state).collect(),
            daemons: now
                .daemons
                .iter()
                .map(|machine| proto::Machine {
                    daemon_id: machine.daemon.to_string(),
                    host: machine.host.clone().unwrap_or_default(),
                    socket: machine.socket_path.clone(),
                    started_by_zeno: machine.started,
                    panes: u32::try_from(machine.panes).unwrap_or(u32::MAX),
                    directories: machine.directories.clone(),
                    state: machine.health.as_str().to_string(),
                    detail: machine.detail.clone(),
                    color: zeno_core::roster::machine_color(&machine.daemon, &colors).to_string(),
                    round_trip_ms: machine
                        .round_trip
                        .map(|took| u32::try_from(took.as_millis()).unwrap_or(u32::MAX)),
                })
                .collect(),
            places: places(&now.view),
            name: now.name.clone(),
            install: zeno_daemon_proto::install::INSTALL.to_string(),
            windows: now
                .others
                .iter()
                .map(|other| proto::OtherWindow {
                    name: other.name.clone(),
                    pid: other.pid,
                    tabs: unnumbered(
                        convert::roster(
                            &other.roster,
                            &zeno_core::Numbering::Panes,
                            &BTreeMap::new(),
                        )
                        .tabs,
                    ),
                })
                .collect(),
            layouts,
            grids,
            asking: now.asking,
            groups: now.groups,
            quick_terminal: now.quick_terminal.map(Box::new),
            parent_callsigns,
            knows_pane_types: true,
        })),
    }
}

/// What the parent of each helper the answer lists answers to, by the parent's id.
fn parent_callsigns(now: &session::WindowNow) -> HashMap<String, String> {
    let rosters = std::iter::once(&now.roster).chain(now.others.iter().map(|other| &other.roster));
    rosters
        .flat_map(|roster| roster.tabs.iter().chain(&roster.hidden))
        .flat_map(|tab| &tab.panes)
        .filter_map(|pane| {
            let parent = pane.parent.as_ref()?;
            Some((parent.to_string(), session::callsign(&pane.key.daemon, parent)?))
        })
        .collect()
}

/// Every tab's arrangement and every pane's size, for a read that asked for the layout.
fn laid_out(now: &session::WindowNow) -> (Vec<proto::TabLayout>, Vec<proto::PaneGrid>) {
    let layouts = now
        .layouts
        .iter()
        .map(|view| {
            let described = convert::view(view);
            proto::TabLayout {
                tab_id: described.tab_id,
                places: places(view),
                tree: described.tree,
                floating: described.floating,
                zoomed_pane_id: described.zoomed_pane_id,
                zoomed_pane_ids: described.zoomed_pane_ids,
                zoomed_count: described.zoomed_count,
                tab_tile_count: described.tab_tile_count,
                keyboard_pane_id: described.keyboard_pane_id,
            }
        })
        .collect();
    let grids = now
        .grids
        .iter()
        .map(|(daemon, pane, grid)| proto::PaneGrid {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            cols: grid.cols,
            rows: grid.rows,
        })
        .collect();
    (layouts, grids)
}

/// Another window's tabs, with what this window would have said about its own taken off: they are
/// that window's to number and to show, and a place counted here is one no chord there reaches.
fn unnumbered(mut tabs: Vec<proto::RosterTab>) -> Vec<proto::RosterTab> {
    for tab in &mut tabs {
        tab.place = 0;
        tab.tab_press = 0;
        // Nothing of another window's is on this window's screen, whatever that window shows.
        tab.on_screen = false;
        for pane in &mut tab.panes {
            pane.place = 0;
            pane.tab_press = 0;
            pane.on_screen = false;
        }
    }
    tabs
}

/// Where each pane on screen sits, for a caller that cannot look at the window.
fn places(view: &View) -> Vec<proto::PanePlace> {
    view.places()
        .into_iter()
        .map(|(pane, rect)| proto::PanePlace {
            daemon_id: pane.daemon.to_string(),
            pane_id: pane.pane.to_string(),
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
        .collect()
}

/// Which chord means what, as the config file left it.
///
/// One builder for the read and the event, so the answer a launch gets and the answer a reload
/// sends cannot drift into two shapes.
fn bindings_message() -> proto::Bindings {
    let bindings = session::startup::bindings();
    proto::Bindings {
        bindings: bindings
            .all()
            .map(|(action, chord)| proto::Binding {
                in_text_field: action.in_text_field(),
                in_url_canvas: action.in_url_canvas(),
                ..binding_message(action.as_str(), chord)
            })
            .chain(bindings.plugins().map(|(action, chord)| binding_message(action, Some(chord))))
            .collect(),
        with_arguments: bindings
            .argument_bindings()
            .iter()
            .map(|argument| {
                let action = Action::parse_catalog(&argument.action);
                proto::bindings::ArgumentBinding {
                    binding: Some(proto::Binding {
                        in_text_field: action.is_some_and(Action::in_text_field),
                        in_url_canvas: action.is_some_and(Action::in_url_canvas),
                        ..binding_message(&argument.action, Some(argument.chord))
                    }),
                    args_json: argument.args_json(),
                }
            })
            .collect(),
        text: session::startup::pane_input()
            .text
            .keys()
            .map(|text| binding_message("", Some(Chord::new(text.key, text.modifiers))))
            .collect(),
    }
}

pub(crate) fn binding_message(name: &str, chord: Option<Chord>) -> proto::Binding {
    proto::Binding {
        action: name.to_string(),
        key: chord.map(|chord| chord.key.as_str().to_string()).unwrap_or_default(),
        modifiers: chord
            .into_iter()
            .flat_map(|chord| {
                Modifiers::ALL_NAMES.into_iter().filter(move |(_, bit)| {
                    Modifiers::CHORD.contains(*bit) && chord.modifiers.contains(*bit)
                })
            })
            .map(|(name, _)| name.to_string())
            .collect(),
        ..proto::Binding::default()
    }
}

fn announce_global_hotkeys(config: &config::Config) {
    let settings = proto::GlobalHotkeySettings {
        quick_terminal: config
            .quick_terminal
            .global_hotkey
            .map(|chord| binding_message(&Action::ToggleQuickTerminal.catalog_id(), Some(chord))),
        global_keymap: config
            .global_keymap
            .iter()
            .map(|(action, chord)| binding_message(action, Some(*chord)))
            .collect(),
    };
    crate::ffi::emit(&proto::Event::new(event::Payload::GlobalHotkeySettings(settings)));
}

fn report_global_hotkey_problems(report: &proto::ReportGlobalHotkeyProblems) {
    for (key, problem) in [
        ("config.quick_terminal.global_hotkey", &report.quick_terminal),
        ("config.global_keymap", &report.global_keymap),
    ] {
        if problem.is_empty() {
            session::problems::clear_problem(key, "the global hotkeys are ready");
        } else {
            session::problems::raise_problem(key, Severity::Warning, problem);
        }
    }
}

/// Tells the shell the chords moved, which on macOS is what rebuilds the menu.
fn announce_bindings() {
    crate::ffi::emit(&proto::Event::new(event::Payload::BindingsChanged(proto::BindingsChanged {
        bindings: Some(bindings_message()),
    })));
}

/// Tells the shell what the window should look like now.
pub(crate) fn announce_appearance() {
    crate::ffi::emit(&proto::Event::new(event::Payload::AppearanceChanged(Box::new(
        proto::AppearanceChanged { appearance: Some(appearance_message(false)) },
    ))));
}

/// Splits a pane, putting the new one on the named side of it.
fn split_pane(
    window: WindowId,
    split: &proto::SplitPane,
    from_pane: &str,
    since: Option<u64>,
) -> Response {
    if split.hidden && split.take_focus {
        return Response::failure(zeno_core::making::HIDDEN_AND_FOCUSED);
    }
    let placed_by_type = match placed_by_type(window, split) {
        Ok(placed) => placed,
        Err(refusal) => return *refusal,
    };
    let split = placed_by_type.as_ref().unwrap_or(split);
    if !split.relative_cwd.is_empty()
        && let Err(refusal) = check_split_directory(window, split, from_pane)
    {
        return *refusal;
    }
    let keyboard = Keyboard::asked(split.take_focus, since);
    // Empty is the daemon's own rule rather than this process's directory, and for a split
    // that rule is "wherever the pane you split was".
    let parent = match parent_of(split) {
        Ok(parent) => parent,
        Err(refusal) => return *refusal,
    };
    let mut new = new_terminal(&split.cwd, &split.run, &split.name, split.quiet, parent);
    new.show_in_sidebar = split.show_in_sidebar;
    if let NewPaneBody::Terminal { prompt, typed, .. } = &mut new.body {
        *prompt = (!split.prompt.is_empty()).then(|| split.prompt.clone());
        *typed = (!split.r#type.is_empty()).then(|| {
            Box::new(NewPaneType { name: split.r#type.clone(), args_json: split.args_json.clone() })
        });
    }
    if split.new_tab {
        let (daemon, pane) = if split.new_pane_daemon_id.is_empty() {
            (split.daemon_id.as_str(), split.pane_id.as_str())
        } else {
            (split.new_pane_daemon_id.as_str(), "")
        };
        return make_tab(window, daemon, pane, keyboard, new, false);
    }
    let target = match target(window, &split.daemon_id, &split.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    if split.floating.is_some() {
        if split.hidden {
            return Response::failure("a new pane cannot be both floating and hidden");
        }
        return make_float(window, &target, &split.new_pane_daemon_id, keyboard, new);
    }
    let Some(side) = Side::parse(&split.side) else {
        return Response::failure(format!(
            "the core does not know a side called {:?}, so nothing was split. They are left, \
             right, up and down; the shell builds this from a fixed set, so this is a bug \
             there.",
            split.side
        ));
    };
    make_beside(
        window,
        &target,
        &split.new_pane_daemon_id,
        side,
        split.ratio,
        keyboard,
        new,
        split.hidden,
    )
}

/// `split` with the machine that its type opens on, when nobody named one and the type decides it.
fn placed_by_type(
    window: WindowId,
    split: &proto::SplitPane,
) -> Result<Option<proto::SplitPane>, Box<Response>> {
    let is_named = !split.daemon_id.is_empty() || !split.new_pane_daemon_id.is_empty();
    // A helper is made on its parent's machine.
    if split.r#type.is_empty() || is_named || !split.parent.is_empty() {
        return Ok(None);
    }
    let from = if split.new_tab {
        tab_target(window, &split.daemon_id, &split.pane_id)?
    } else {
        target(window, &split.daemon_id, &split.pane_id)?
    };
    let asked = zeno_daemon_proto::TypeOpensOn {
        r#type: split.r#type.clone(),
        args_json: split.args_json.clone(),
    };
    let opens_on = session::type_opens_on(window, &from.daemon, &asked)
        .map_err(|why| Box::new(Response::failure(why)))?;
    // Naming the machine it would open on anyway would lose the directory of the pane it is from.
    Ok(opens_on
        .filter(|daemon| *daemon != from.daemon)
        .map(|daemon| proto::SplitPane { new_pane_daemon_id: daemon.to_string(), ..split.clone() }))
}

fn check_split_directory(
    window: WindowId,
    split: &proto::SplitPane,
    from_pane: &str,
) -> Result<(), Box<Response>> {
    let destination = if !split.new_pane_daemon_id.is_empty() {
        DaemonId::new(&split.new_pane_daemon_id)
    } else if split.new_tab {
        tab_target(window, &split.daemon_id, &split.pane_id)?.daemon
    } else {
        target(window, &split.daemon_id, &split.pane_id)?.daemon
    };
    let caller = if from_pane.is_empty() {
        None
    } else {
        Some(session::daemon_holding(&PaneId::new(from_pane)).ok_or_else(|| {
            Box::new(Response::failure(format!(
                "Zeno cannot tell which machine holds the calling pane, so it cannot use \
                 relative --cwd {:?}. Give an absolute path on the destination machine.",
                split.relative_cwd
            )))
        })?)
    };
    if !session::same_machine(caller.as_ref(), &destination) {
        return Err(Box::new(Response::failure(format!(
            "The destination daemon {destination} is on another machine, and --cwd {:?} is \
             relative to the caller's directory. Give an absolute path on the destination machine.",
            split.relative_cwd
        ))));
    }
    Ok(())
}

fn set_floating_pane(window: WindowId, set: &proto::SetFloatingPane) -> Response {
    use proto::set_floating_pane::Change as Asked;
    use zeno_core::floating::{Bounds, Change, StackPosition};

    let target = match target(window, &set.daemon_id, &set.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane else { return Response::failure("there is no pane to arrange") };
    let key = PaneKey::new(&target.daemon, &pane);
    let change = match &set.change {
        Some(Asked::Float(_)) => {
            let over = session::tab_of(&target.daemon, &pane);
            Change::Float(session::float_place(window, over.as_ref(), Some(&key)))
        }
        Some(Asked::Tile(_)) => Change::Tile,
        Some(Asked::Bounds(bounds)) => Change::Bounds(Bounds {
            x_fraction: bounds.x_fraction,
            y_fraction: bounds.y_fraction,
            width_fraction: bounds.width_fraction,
            height_fraction: bounds.height_fraction,
        }),
        Some(Asked::Minimized(minimized)) => Change::Minimized(*minimized),
        Some(Asked::StackPosition(position)) => match proto::StackPosition::try_from(*position) {
            Ok(proto::StackPosition::Front) => Change::StackPosition(StackPosition::Front),
            Ok(proto::StackPosition::Back) => Change::StackPosition(StackPosition::Back),
            _ => return Response::failure("choose the front or back of the stack"),
        },
        None => return Response::failure("the request carries no floating change"),
    };
    let tab = (!set.tab_id.is_empty()).then(|| TabId::new(&set.tab_id));
    relayed(session::set_floating(window, &key, tab.as_ref(), change).map(|()| Response::ok()))
}

/// Where a pane floated over its window with no place asked for goes.
fn place_over_window(window: WindowId, daemon: &str, pane: &str) -> proto::FloatingBounds {
    let pane = target(window, daemon, pane)
        .ok()
        .and_then(|target| Some(PaneKey::new(&target.daemon, &target.pane?)));
    let zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction } =
        session::float_place(window, None, pane.as_ref());
    proto::FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction }
}

fn set_window_float(window: WindowId, set: &proto::SetWindowFloat) -> Response {
    use proto::set_window_float::Change as Asked;
    use zeno_core::floating::{Bounds, Change, StackPosition};

    let target = match target(window, &set.daemon_id, &set.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane else { return Response::failure("there is no pane to float") };
    let bounds = |bounds: &proto::FloatingBounds| Bounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    };
    let change = match &set.change {
        Some(Asked::Float(over)) => Change::Float(bounds(over)),
        Some(Asked::Tile(_)) => Change::Tile,
        Some(Asked::Bounds(to)) => Change::Bounds(bounds(to)),
        Some(Asked::Minimized(minimized)) => Change::Minimized(*minimized),
        Some(Asked::StackPosition(position)) => match proto::StackPosition::try_from(*position) {
            Ok(proto::StackPosition::Front) => Change::StackPosition(StackPosition::Front),
            Ok(proto::StackPosition::Back) => Change::StackPosition(StackPosition::Back),
            _ => return Response::failure("choose the front or back of the stack"),
        },
        None => return Response::failure("the request carries no floating change"),
    };
    relayed(
        session::set_window_float(window, &PaneKey::new(&target.daemon, &pane), change)
            .map(|()| Response::ok()),
    )
}

fn make_float(
    window: WindowId,
    target: &Target,
    onto: &str,
    keyboard: Keyboard,
    new: NewPane,
) -> Response {
    let daemon = if onto.is_empty() { target.daemon.clone() } else { DaemonId::new(onto) };
    if !session::is_following(&daemon) {
        return no_such_daemon(window, &daemon);
    }
    let tab = match target.pane.as_ref() {
        Some(anchor) => {
            let Some(tab) = session::tab_of(&target.daemon, anchor) else {
                return Response::failure("the pane to float over is gone");
            };
            match session::floating_tab(window, &tab, &daemon) {
                Ok(true) => {
                    let place = session::float_place(window, Some(&tab), None);
                    let spot = spanning::Spot::Floating(place);
                    let from = session::Beside {
                        pane: PaneKey::new(&target.daemon, anchor),
                        side: Side::Right,
                    };
                    let arriving = session::Arriving::Made { new, keyboard, split: Some(&from) };
                    return relayed(
                        session::arrive(window, &daemon, &tab, &spot, &arriving).map(made_or_ok),
                    );
                }
                Ok(false) => tab,
                Err(why) => return relayed(Err(why)),
            }
        }
        None => session::mint_tab(),
    };
    let bounds = session::float_place(window, Some(&tab), None);
    let intent = BackendIntent::CreatePane {
        placement: PanePlacement::Floating { tab, anchor: target.pane.clone(), bounds },
        new,
    };
    placed(submit(window, &daemon, &intent, keyboard), target)
}

#[expect(clippy::too_many_arguments, reason = "one split placement for both pane kinds")]
fn make_beside(
    window: WindowId,
    target: &Target,
    onto: &str,
    side: Side,
    ratio: f32,
    keyboard: Keyboard,
    new: NewPane,
    hidden: bool,
) -> Response {
    let (daemon, pane) = (&target.daemon, target.pane.as_ref());
    // A pane made hidden is not a split: no window shows it, so it goes in a tab of its own,
    // starting where the split pane is, or on the machine named for it with nothing to inherit.
    if hidden {
        if !onto.is_empty() && onto != daemon.as_str() {
            let onto = DaemonId::new(onto);
            if !session::is_following(&onto) {
                return no_such_daemon(window, &onto);
            }
            return open_a_tab(window, &onto, None, keyboard, new, true);
        }
        return open_a_tab(window, daemon, pane, keyboard, new, true);
    }
    // A machine showing nothing has nothing to split, and what was asked for is a pane on it.
    // Refusing here would leave `--daemon` unable to reach the machine it is most needed for -
    // the one holding no panes, which is every devenv on the day it is attached.
    let Some(pane) = pane else {
        return open_a_tab(window, daemon, None, keyboard, new, false);
    };
    // Zero is proto3's unset, so the daemon chooses the ratio.
    let ratio = (ratio > 0.0).then_some(ratio);
    if !onto.is_empty() && onto != daemon.as_str() {
        return split_onto(window, &DaemonId::new(onto), pane, side, ratio, keyboard, new);
    }
    let intent = BackendIntent::CreatePane {
        placement: PanePlacement::Beside { pane: pane.clone(), side, ratio, join_zoom: false },
        new,
    };
    placed(submit(window, daemon, &intent, keyboard), target)
}

/// Puts a new pane on another machine beside the pane being split, on the side asked for,
/// whichever machine runs it: the tab is one tree over every machine it spans, so below a laptop
/// pane is a place a devenv pane can go (MIP-8, section 6; Fencil:
/// spanning-tab-merge-and-window-writes).
///
/// A tab whose machines cannot keep such a tree, because one runs a daemon from before it, still
/// grows the old way: the new pane splits the pane that machine's part is showing, or the machine
/// joins the tab as a part of its own beside the split pane's, before it for left or up and after
/// it for right or down.
///
/// The split pane's directory goes nowhere. It is a path on the other machine, and the daemon
/// would start the new pane in a directory that may not exist here.
fn split_onto(
    window: WindowId,
    onto: &DaemonId,
    beside: &PaneId,
    side: Side,
    ratio: Option<f32>,
    keyboard: Keyboard,
    new: NewPane,
) -> Response {
    if !session::is_following(onto) {
        return no_such_daemon(window, onto);
    }
    let Some(tab) = session::tab_of_pane(beside) else {
        let cost = format!("there was no tab to put a pane on {onto} in");
        return Response::failure(session::why_no_pane(beside, &cost));
    };
    let from = session::daemon_holding(beside)
        .map(|daemon| session::Beside { pane: PaneKey::new(&daemon, beside), side });
    if session::tree_cannot_place(window, &tab, onto).is_none() {
        let spot = spanning::Spot::Beside { pane: beside.clone(), side, ratio };
        let arriving = session::Arriving::Made { new, keyboard, split: from.as_ref() };
        return relayed(session::arrive(window, onto, &tab, &spot, &arriving).map(made_or_ok));
    }
    let placement = if let Some(pane) = session::pane_in_part(window, onto, &tab) {
        PanePlacement::Beside { pane, side, ratio, join_zoom: false }
    } else {
        let hidden = session::tab_is_hidden(&tab);
        PanePlacement::JoinTab { tab, hidden }
    };
    let intent = BackendIntent::CreatePane { placement, new };
    relayed(session::submit_from(window, onto, &intent, keyboard, from.as_ref()).map(made_or_ok))
}

static OPEN_URL_LIMITER: std::sync::LazyLock<std::sync::Mutex<zeno_core::open_url::RateLimiter>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(zeno_core::open_url::RateLimiter::default()));

/// Clears the `zeno open` rate-limit window between tests in one process.
pub(crate) fn reset_open_url_rate_limit() {
    OPEN_URL_LIMITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

#[derive(Clone, Copy)]
enum UrlMachine {
    Caller,
    Here,
}

fn open_url(window: WindowId, url: &str, from_pane: &str, machine: UrlMachine) -> Response {
    let context = || {
        session::open_url_context(window, from_pane)
            .map_err(|reason| (ProgramRefusal::NeedsWindow, reason))
    };
    match open_in_browser(url, from_pane, machine, context) {
        Ok(()) => Response::ok(),
        Err((_, reason)) => Response::failure(reason),
    }
}

fn require_open_urls(asker: &str) -> Result<(), (ProgramRefusal, String)> {
    if session::open_urls_allowed() {
        return Ok(());
    }
    let reason = "open_urls is set to deny in config.toml";
    log::warn(
        "open_url.refused",
        fields! {
            "asker" => asker,
            "reason" => reason,
            "impact" => "no browser was opened",
        },
    );
    Err((ProgramRefusal::Policy, reason.to_string()))
}

/// Opens `url` in the browser through the window `context` finds, which is asked only once the
/// URL may be opened at all. `asker` is who wants it, for the log.
fn open_in_browser(
    url: &str,
    asker: &str,
    machine: UrlMachine,
    context: impl FnOnce() -> Result<session::OpenUrlContext, (ProgramRefusal, String)>,
) -> Result<(), (ProgramRefusal, String)> {
    require_open_urls(asker)?;
    let mut valid = match zeno_core::open_url::validate(url) {
        Ok(valid) => valid,
        Err(reason) => {
            log::warn(
                "open_url.refused",
                fields! {
                    "asker" => asker,
                    "reason" => reason.as_str(),
                    "impact" => "no browser was opened",
                },
            );
            return Err((ProgramRefusal::Invalid, reason));
        }
    };
    let context = context()?;
    let origin = valid.origin();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let limited = OPEN_URL_LIMITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .check(&context.rate_key, now_ms);
    if let Err(limit) = limited {
        let scope = match limit {
            zeno_core::open_url::RateLimit::PerSource => "pane",
            zeno_core::open_url::RateLimit::Global => "global",
        };
        log::warn(
            "open_url.throttled",
            fields! {
                "window" => context.window.as_str(),
                "daemon" => context.daemon_id.as_str(),
                "pane" => context.pane_id.as_str(),
                "origin" => origin.as_str(),
                "scope" => scope,
                "impact" => "browser open refused due to rate limit",
            },
        );
        let reason = "too many URLs opened recently; wait a few seconds before opening another";
        return Err((ProgramRefusal::RateLimited, reason.to_string()));
    }
    if matches!(machine, UrlMachine::Caller)
        && let Some((daemon, pane)) = &context.remote
        && let Some(link) = zeno_core::open_url::loopback_link(&valid.url)
    {
        let pane = pane.as_ref().map(|pane| PaneKey::new(daemon, pane));
        valid = forward_link(daemon, pane.as_ref(), &link, ForwardUse::Browser)
            .and_then(|url| zeno_core::open_url::validate(&url))
            .map_err(|reason| (ProgramRefusal::Unspecified, reason))?;
        // Making the forward can take seconds, and the setting may have changed meanwhile.
        require_open_urls(asker)?;
    }
    let origin = valid.origin();
    // Log scheme, host, and origin only: the URL path or query may carry OAuth or login tokens.
    log::info(
        "open_url.requested",
        fields! {
            "window" => context.window.as_str(),
            "daemon" => context.daemon_id.as_str(),
            "pane" => context.pane_id.as_str(),
            "scheme" => valid.scheme.as_str(),
            "host" => valid.host.as_str(),
            "origin" => origin.as_str(),
        },
    );
    crate::ffi::emit(
        &proto::Event::new(event::Payload::OpenUrlRequested(proto::OpenUrlRequested {
            url: valid.url,
            origin,
            daemon_id: context.daemon_id,
            pane_id: context.pane_id,
            source: context.source,
        }))
        .for_window(context.window),
    );
    Ok(())
}

fn open_canvas(window: WindowId, mut open: proto::OpenCanvas, from: &str) -> Response {
    let document = match canvas_document(open.document.take()) {
        Ok(document) => document,
        Err(detail) => return Response::failure(detail),
    };
    if let Err(refusal) = url_canvas_allowed(&document, from) {
        return Response::failure(refusal);
    }
    let note = canvas_note(&document);
    let mut answer = place_canvas(window, &open, document, from);
    if let Some(response::Payload::Made(made)) = answer.payload.as_mut() {
        made.note = note;
    }
    answer
}

fn place_canvas(
    window: WindowId,
    open: &proto::OpenCanvas,
    document: CanvasDocument,
    from: &str,
) -> Response {
    use proto::open_canvas::Placement;
    let new = NewPane {
        name: wanted_name(&open.name),
        show_in_sidebar: open.show_in_sidebar,
        body: NewPaneBody::Canvas {
            document,
            opened_by: (!from.is_empty()).then(|| PaneId::new(from)),
        },
        ..NewPane::default()
    };
    let keyboard = if open.take_focus { Keyboard::Follows } else { Keyboard::StaysPut };
    if open.hidden && open.take_focus {
        return Response::failure(zeno_core::making::HIDDEN_AND_FOCUSED);
    }
    if open.floating.is_some() {
        if open.hidden {
            return Response::failure("a new pane cannot be both floating and hidden");
        }
        let (daemon_id, pane_id, onto) = match &open.placement {
            Some(Placement::Beside(at)) => {
                (at.daemon_id.as_str(), at.pane_id.as_str(), at.new_pane_daemon_id.as_str())
            }
            Some(Placement::NewTab(at)) => (at.daemon_id.as_str(), at.pane_id.as_str(), ""),
            None => ("", "", ""),
        };
        let target = match target(window, daemon_id, pane_id) {
            Ok(target) => target,
            Err(refusal) => return *refusal,
        };
        return make_float(window, &target, onto, keyboard, new);
    }
    if open.hidden {
        let (daemon_id, pane_id) = match &open.placement {
            Some(Placement::Beside(at)) => {
                if at.new_pane_daemon_id.is_empty() {
                    (at.daemon_id.as_str(), at.pane_id.as_str())
                } else {
                    (at.new_pane_daemon_id.as_str(), "")
                }
            }
            Some(Placement::NewTab(at)) => (at.daemon_id.as_str(), at.pane_id.as_str()),
            None => ("", ""),
        };
        return make_tab(window, daemon_id, pane_id, Keyboard::StaysPut, new, true);
    }
    match &open.placement {
        Some(Placement::Beside(at)) => {
            let Some(side) = Side::parse(&at.side) else {
                return Response::failure(format!("unknown canvas split side {:?}", at.side));
            };
            let target = match target(window, &at.daemon_id, &at.pane_id) {
                Ok(target) => target,
                Err(refusal) => return *refusal,
            };
            make_beside(
                window,
                &target,
                &at.new_pane_daemon_id,
                side,
                at.ratio,
                keyboard,
                new,
                false,
            )
        }
        Some(Placement::NewTab(at)) => {
            make_tab(window, &at.daemon_id, &at.pane_id, keyboard, new, false)
        }
        None => Response::failure("a canvas needs a split or tab placement"),
    }
}

pub(crate) fn open_conversation_pane(
    window: WindowId,
    group: zeno_core::attention::ConversationTarget,
    placement: &str,
    pane_id: &str,
    new_pane_daemon_id: &str,
    keyboard: Keyboard,
) -> Response {
    let new = NewPane { body: NewPaneBody::Conversation(group), ..NewPane::default() };
    if placement == "hidden" {
        let anchor = if new_pane_daemon_id.is_empty() { pane_id } else { "" };
        return make_tab(window, new_pane_daemon_id, anchor, Keyboard::StaysPut, new, true);
    }
    if placement == "floating" {
        let target = match target(window, "", pane_id) {
            Ok(target) => target,
            Err(refusal) => return *refusal,
        };
        return make_float(window, &target, new_pane_daemon_id, keyboard, new);
    }
    if placement == "tab" || (pane_id.is_empty() && session::focused_daemon(window).is_none()) {
        let anchor = if new_pane_daemon_id.is_empty() { pane_id } else { "" };
        return make_tab(window, new_pane_daemon_id, anchor, keyboard, new, false);
    }
    let side = match placement {
        "" => Side::Right,
        side => match Side::parse(side) {
            Some(side) => side,
            None => return Response::failure(format!("unknown conversation split side {side:?}")),
        },
    };
    match target(window, "", pane_id) {
        Ok(target) => {
            make_beside(window, &target, new_pane_daemon_id, side, 0.0, keyboard, new, false)
        }
        Err(refusal) => *refusal,
    }
}

/// What the author of `document` is told about showing it under this window's `canvas_policy`.
fn canvas_note(document: &CanvasDocument) -> String {
    canvas::remote_resources_note(document, session::canvas_policy()).unwrap_or_default()
}

/// Whether `payload` opens a URL canvas or writes a URL to one.
fn asks_for_url_canvas(payload: &request::Payload) -> bool {
    let document = match payload {
        request::Payload::OpenCanvas(open) => open.document.as_ref(),
        request::Payload::WriteCanvas(write) => write.document.as_ref(),
        _ => None,
    };
    document.is_some_and(|document| document.kind() == proto::CanvasKind::Url)
}

/// Whether a URL document may be opened or written now, for a document that is one: a page
/// from the web loads only under `canvas_policy = "unrestricted"`, whoever asks. The log line
/// names the page's origin and never its URL, whose path or query may carry a token.
fn url_canvas_allowed(document: &CanvasDocument, from: &str) -> Result<(), String> {
    if document.kind != CanvasDocumentKind::Url {
        return Ok(());
    }
    if let Some(reason) = canvas::url_refusal(session::canvas_policy()) {
        log::warn(
            "canvas_url.refused",
            fields! {
                "pane" => from,
                "reason" => reason.as_str(),
                "impact" => "no URL canvas was opened or written",
            },
        );
        return Err(reason);
    }
    if let Ok(valid) = canvas::validate_url(&document.bytes) {
        log::info(
            "canvas_url.requested",
            fields! {
                "pane" => from,
                "scheme" => valid.scheme.as_str(),
                "host" => valid.host.as_str(),
                "origin" => valid.origin(),
            },
        );
    }
    Ok(())
}

fn canvas_document(document: Option<proto::CanvasDocument>) -> Result<CanvasDocument, String> {
    let document = document.ok_or("a canvas needs a document")?;
    let kind = match document.kind() {
        proto::CanvasKind::Markdown => CanvasKind::Markdown,
        proto::CanvasKind::Html => CanvasKind::Html,
        proto::CanvasKind::Image => CanvasKind::Image,
        proto::CanvasKind::Url => CanvasKind::Url,
        proto::CanvasKind::Unspecified => CanvasKind::Unknown,
    };
    let daemon = session::canvas_navigation::named_machine(&document.machine)?;
    CanvasDocument::from_parts(kind, document.body, document.title, &document.image_type, daemon)
}

fn original_canvas(document: CanvasDocument) -> proto::CanvasDocument {
    let kind = convert::canvas_kind(document.kind.into());
    let image_type = match document.kind {
        CanvasDocumentKind::Image(image) => image.media_type().into(),
        _ => String::new(),
    };
    proto::CanvasDocument {
        kind: kind.into(),
        image_type,
        title: document.title,
        body: document.bytes,
        machine: session::attached_as(&document.daemon)
            .map_or(document.daemon, |machine| machine.to_string()),
    }
}

fn canvas_target(
    window: WindowId,
    daemon: &str,
    pane: &str,
    from: &str,
) -> Result<Target, Box<Response>> {
    if !pane.is_empty() {
        return target(window, daemon, pane);
    }
    if !daemon.is_empty() && !session::is_following(&DaemonId::new(daemon)) {
        return Err(Box::new(no_such_daemon(window, &DaemonId::new(daemon))));
    }
    session::canvas_opened_by(from, daemon)
        .map(|key| Target { daemon: key.daemon, pane: Some(key.pane), held: true })
        .map_err(|detail| Box::new(Response::failure(detail)))
}

fn write_canvas(window: WindowId, write: proto::WriteCanvas, from: &str) -> Response {
    let document = match canvas_document(write.document) {
        Ok(document) => document,
        Err(detail) => return Response::failure(detail),
    };
    if let Err(refusal) = url_canvas_allowed(&document, from) {
        return Response::failure(refusal);
    }
    let target = match canvas_target(window, &write.daemon_id, &write.pane_id, from) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let pane = target.pane.as_ref().expect("a canvas target always resolves a pane");
    let note = canvas_note(&document);
    let leaves_the_web = document.kind != CanvasDocumentKind::Url;
    let written = session::write_canvas(&target.daemon, pane, document).map(|revision| Response {
        payload: Some(response::Payload::CanvasWritten(proto::CanvasWritten { revision, note })),
    });
    // A canvas that stops being a URL canvas has no page to ask for its forwards back.
    if leaves_the_web && written.is_ok() {
        session::canvas_navigation::release_page_forwards(&target.daemon, pane);
    }
    placed(written, &target)
}

/// Tells the window showing a URL canvas to move its page, which the web view holds. With no
/// pane named, a caller in a pane means the URL canvas it opened, and the window itself means
/// the pane with its keyboard.
fn canvas_navigate(window: WindowId, navigate: &proto::CanvasNavigate, from: &str) -> Response {
    if navigate.step() == proto::CanvasStep::Unspecified {
        return Response::failure("a canvas step is focus_url, reload, back or forward");
    }
    let found = if navigate.pane_id.is_empty() && from.is_empty() {
        let Some(pane) = session::focused_pane(window) else {
            return Response::failure("no pane has this window's keyboard");
        };
        target(window, &navigate.daemon_id, pane.as_str())
    } else {
        canvas_target(window, &navigate.daemon_id, &navigate.pane_id, from)
    };
    let found = match found {
        Ok(found) => found,
        Err(refusal) => return *refusal,
    };
    let pane = found.pane.as_ref().expect("a canvas target always resolves a pane");
    if let Err(refusal) = session::canvas_navigation::require_url_canvas(&found.daemon, pane) {
        return Response::failure(refusal);
    }
    // Focusing the field moves the keyboard inside the window, so it is only for the canvas
    // that already has it: any pane can ask, and one asking for another would take the keys
    // from whatever somebody is typing into.
    if navigate.step() == proto::CanvasStep::FocusUrl
        && session::canvas_with_keyboard(window, &found.daemon, pane).is_none()
    {
        return Response::failure(
            "the address field takes the keyboard only in the canvas that already has it; \
             go to the canvas first with `zeno focus`",
        );
    }
    request_canvas_step(&found.daemon, pane, navigate.step());
    Response::ok()
}

/// Tells the shell to move a URL canvas's page. For no window by name: the shell hands it to
/// whichever window draws the canvas, which is not the asking pane's window when the canvas was
/// moved to another.
fn request_canvas_step(daemon: &DaemonId, pane: &PaneId, step: proto::CanvasStep) {
    crate::ffi::emit(&proto::Event::new(event::Payload::CanvasStepRequested(
        proto::CanvasStepRequested {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            step: step.into(),
        },
    )));
}

/// Does what a plugin or an API client of `daemon` asked of this app's windows, and answers it.
pub(crate) fn do_for_program(daemon: &DaemonId, asked: zeno_daemon_client::control::WindowAsked) {
    use zeno_daemon_client::control::WindowAsk;

    let done = match &asked.ask {
        WindowAsk::NavigateCanvas(ask) => navigate_for_program(daemon, ask),
        WindowAsk::OpenUrl(ask) => {
            open_in_browser(&ask.url, &ask.asker, UrlMachine::Caller, || {
                session::program_url_context(daemon, &ask.asker)
            })
        }
    };
    asked.answer(done);
}

fn no_window() -> (ProgramRefusal, String) {
    (ProgramRefusal::NeedsWindow, "this Zeno has no window open; nothing was done".to_string())
}

fn navigate_for_program(
    daemon: &DaemonId,
    asked: &zeno_daemon_proto::NavigateCanvas,
) -> Result<(), (ProgramRefusal, String)> {
    use zeno_daemon_proto::CanvasMove;

    let step = match asked.r#move() {
        CanvasMove::Reload => proto::CanvasStep::Reload,
        CanvasMove::Back => proto::CanvasStep::Back,
        CanvasMove::Forward => proto::CanvasStep::Forward,
        CanvasMove::Unspecified => {
            let reason = "a canvas's page moves by reload, back or forward".to_string();
            return Err((ProgramRefusal::Unspecified, reason));
        }
    };
    if !session::has_open_window() {
        return Err(no_window());
    }
    let pane = PaneId::new(&asked.pane);
    session::canvas_navigation::require_url_canvas(daemon, &pane)
        .map_err(|reason| (ProgramRefusal::Unspecified, reason))?;
    request_canvas_step(daemon, &pane, step);
    Ok(())
}

/// Asks the window showing a terminal pane to enter or leave keyboard copy mode on it.
fn copy_mode(window: WindowId, asked: &proto::CopyMode) -> Response {
    let found = match target(window, &asked.daemon_id, &asked.pane_id) {
        Ok(found) => found,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = found.pane else {
        return Response::failure("no pane has this window's keyboard");
    };
    if let Err(refusal) = session::require_grid(&found.daemon, &pane) {
        return Response::failure(refusal);
    }
    crate::ffi::emit(&proto::Event::new(event::Payload::CopyModeRequested(
        proto::CopyModeRequested { daemon_id: found.daemon.to_string(), pane_id: pane.to_string() },
    )));
    Response::ok()
}

fn copy_mode_step(window: WindowId, step: &proto::CopyModeStep) -> Response {
    match session::copy_mode::step(window, step) {
        Ok(result) => Response { payload: Some(response::Payload::CopyModeResult(result)) },
        Err(refusal) => Response::failure(refusal),
    }
}

/// Says where a URL canvas loads `url` from. A page on the loopback of the SSH machine the
/// canvas is on has its port forwarded to this machine first, off this thread, since a forward
/// takes SSH round trips the shell's main thread must not wait on: CanvasForwarded carries the
/// outcome. Any other URL loads as it is, and lets go of what was forwarded for the canvas.
/// Not subject to `open_urls`, which is about programs asking: this is the page the person is
/// looking at going somewhere.
fn canvas_forward(forward: proto::CanvasForward) -> Response {
    let daemon = DaemonId::new(&forward.daemon_id);
    let pane = PaneId::new(&forward.pane_id);
    if let Err(refusal) = session::canvas_navigation::require_url_canvas(&daemon, &pane) {
        return Response::failure(refusal);
    }
    let answer = |forwarding: bool, url: String| Response {
        payload: Some(response::Payload::CanvasForwarding(proto::CanvasForwarding {
            forwarding,
            url,
        })),
    };
    // Said apart from a URL that needs no forward: the shell takes that answer to mean the
    // canvas's loopback is this machine's own.
    if let Err(refusal) = canvas::validate_url(forward.url.as_bytes()) {
        return Response::failure(refusal);
    }
    let machine = match session::canvas_navigation::ssh_machine_of_page(&daemon, &pane) {
        Ok(machine) => machine,
        Err(refusal) => return Response::failure(refusal),
    };
    let link = zeno_core::open_url::loopback_link(&forward.url);
    let Some((machine, link)) = machine.zip(link) else {
        session::canvas_navigation::release_page_forwards(&daemon, &pane);
        return answer(false, forward.url);
    };
    let pane = PaneKey::new(&daemon, &pane);
    session::canvas_navigation::page_forward_asked(&pane, &machine);
    let forwarded = move |url: String, error: String| {
        crate::ffi::emit(&proto::Event::new(event::Payload::CanvasForwarded(
            proto::CanvasForwarded {
                daemon_id: forward.daemon_id.clone(),
                pane_id: forward.pane_id.clone(),
                logical_url: forward.url.clone(),
                url,
                error,
                page_id: forward.page_id,
            },
        )));
    };
    let forwarding = move || match forward_link(&machine, Some(&pane), &link, ForwardUse::Page) {
        Ok(url) => forwarded(url, String::new()),
        Err(why) => forwarded(String::new(), why),
    };
    if let Err(error) =
        std::thread::Builder::new().name("canvas link forward".into()).spawn(forwarding)
    {
        return Response::failure(format!("could not start forwarding the page: {error}"));
    }
    answer(true, String::new())
}

fn emit_canvas(window: WindowId, asked: proto::EmitCanvas, from: &str) -> Response {
    let target = match canvas_target(window, &asked.daemon_id, &asked.pane_id, from) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let pane = target.pane.as_ref().expect("a canvas target always resolves a pane");
    let sent = session::emit_canvas(&target.daemon, pane, asked.name, asked.data_json);
    placed(sent.map(|()| Response::ok()), &target)
}

/// Asks the window drawing a canvas for a picture of its page, and waits for it.
fn screenshot_canvas(window: WindowId, asked: &proto::ScreenshotCanvas, from: &str) -> Response {
    let target = match canvas_target(window, &asked.daemon_id, &asked.pane_id, from) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let pane = target.pane.as_ref().expect("a canvas target always resolves a pane");
    if let Err(refusal) = session::canvas_navigation::require_canvas(&target.daemon, pane) {
        return Response::failure(refusal);
    }
    match crate::asks::take_canvas(&target.daemon, pane, asked.full_page) {
        Ok(mut screenshot) => {
            screenshot.full_page = asked.full_page;
            Response { payload: Some(response::Payload::CanvasScreenshot(screenshot)) }
        }
        Err(refusal) => Response::failure(refusal),
    }
}

/// Asks the window drawing a canvas to scroll its page, and waits to hear where it is now.
fn scroll_canvas(window: WindowId, asked: &proto::ScrollCanvas, from: &str) -> Response {
    let to = match canvas::CanvasScroll::parse(&asked.to, asked.by_pages) {
        Ok(to) => to,
        Err(refusal) => return Response::failure(refusal),
    };
    let target = match canvas_target(window, &asked.daemon_id, &asked.pane_id, from) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let pane = target.pane.as_ref().expect("a canvas target always resolves a pane");
    if let Err(refusal) = session::canvas_navigation::require_canvas(&target.daemon, pane) {
        return Response::failure(refusal);
    }
    match crate::asks::scroll_canvas(&target.daemon, pane, to) {
        Ok(scrolled) => Response { payload: Some(response::Payload::CanvasScrolled(scrolled)) },
        Err(refusal) => Response::failure(refusal),
    }
}

/// The picture of a window a program asked a daemon for, taken as the CLI's is.
pub(crate) fn screenshot_window_for_program(
    window: &str,
) -> Result<proto::WindowScreenshot, String> {
    let asked = Request::new(request::Payload::ScreenshotWindow(proto::ScreenshotWindow {}))
        .for_window(window);
    match handle(asked, Origin::Socket).payload {
        Some(response::Payload::WindowScreenshot(screenshot)) => Ok(screenshot),
        Some(response::Payload::Failure(failure)) => Err(failure.reason),
        _ => Err("the window answered with no picture".into()),
    }
}

/// Hands a window a click or a key, and waits to hear what took it.
fn send_input(window: WindowId, named: bool, input: proto::SendInput) -> Response {
    match crate::asks::give_input(&session::window_name(window), named, input) {
        Ok(given) => Response { payload: Some(response::Payload::InputGiven(given)) },
        Err(refusal) => Response::failure(refusal),
    }
}

/// Asks a window for a picture of itself, and waits for it.
fn screenshot_window(window: WindowId) -> Response {
    match crate::asks::take_window(&session::window_name(window)) {
        Ok(screenshot) => {
            Response { payload: Some(response::Payload::WindowScreenshot(screenshot)) }
        }
        Err(refusal) => Response::failure(refusal),
    }
}

fn read_canvas(window: WindowId, read: &proto::ReadCanvas, from: &str) -> Response {
    let target = match canvas_target(window, &read.daemon_id, &read.pane_id, from) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let pane = target.pane.as_ref().expect("a canvas target always resolves a pane");
    let read = match session::read_canvas(&target.daemon, pane) {
        // A read asks for no change, which the words for any other refusal speak of.
        Err(Refusal::Declined(why)) => return Response::failure(why),
        read => read,
    };
    let answer = read.map(|read| Response {
        payload: Some(response::Payload::CanvasRead(proto::CanvasRead {
            revision: read.revision,
            document: Some(original_canvas(read.document)),
            script_errors: read.script_errors.map(convert::script_errors),
        })),
    });
    placed(answer, &target)
}

fn report_canvas_script_errors(report: proto::ReportCanvasScriptErrors) -> Response {
    if report.daemon_id.is_empty() || report.pane_id.is_empty() {
        return Response::failure("a canvas page's script errors need its daemon and pane IDs");
    }
    let errors = report.script_errors.map(convert::reported_script_errors);
    let reported = session::canvas_errors::report(
        &DaemonId::new(&report.daemon_id),
        &PaneId::new(&report.pane_id),
        report.revision,
        errors,
    );
    match reported {
        Ok(()) => Response::ok(),
        Err(refusal) => Response::failure(refusal.detail()),
    }
}

/// What a canvas's page asked for through `window.zeno`.
fn canvas_bridge_call(call: proto::CanvasBridgeCall) -> Response {
    use proto::canvas_bridge_call::Call;
    use session::canvas_bridge;

    if call.daemon_id.is_empty() || call.pane_id.is_empty() {
        return Response::failure("a canvas page's call needs its daemon and pane IDs");
    }
    let daemon = DaemonId::new(&call.daemon_id);
    let canvas = PaneId::new(&call.pane_id);
    match call.call {
        Some(Call::Post(post)) => {
            let posted = canvas_bridge::post(
                &daemon,
                &canvas,
                &post.body,
                post.group.as_deref(),
                post.delivery.as_deref(),
            );
            match posted {
                Ok(posted) => Response {
                    payload: Some(response::Payload::CanvasBridgePosted(
                        proto::CanvasBridgePosted { group: posted.group, seq: posted.seq },
                    )),
                },
                Err(refusal) => refused_to_a_page(refusal),
            }
        }
        Some(Call::Action(run)) => {
            let ran = canvas_bridge::run_action(
                &daemon,
                &canvas,
                &run.action,
                &run.args_json,
                run.pane.as_deref(),
            );
            match ran {
                Ok(step) => plugin_action_stepped(&daemon, step).unwrap_or_else(Response::failure),
                Err(refusal) => refused_to_a_page(refusal),
            }
        }
        None => Response::failure("a canvas page's call is a post or an action"),
    }
}

fn terminal_link_click(window: WindowId, click: proto::TerminalLinkClick) -> Response {
    use proto::terminal_link_click::Target;
    use session::link_rules;

    let clicked = match link_rules::clicked_terminal(window, &click.daemon_id, &click.pane_id) {
        Ok(key) => key,
        Err(reason) => return Response::failure(reason),
    };
    let Some(matched) = click.matched else {
        return Response::failure("a terminal link click needs its match");
    };
    match click.target {
        Some(Target::UrlTemplate(template)) => match link_rules::expand_click(template, &matched) {
            Ok(url) => Response {
                payload: Some(response::Payload::TerminalLinkUrl(proto::TerminalLinkUrl { url })),
            },
            Err(reason) => Response::failure(reason),
        },
        Some(Target::Action(action)) => match link_rules::run_action(clicked, &action, matched) {
            Ok((daemon, step)) => {
                plugin_action_stepped(&daemon, step).unwrap_or_else(Response::failure)
            }
            Err(refusal) => plugin_action_refused(refusal),
        },
        None => Response::failure("a terminal link click needs a URL template or plugin action"),
    }
}

/// A refusal as a page hears it: the sentence alone, which its script is handed as an error's
/// message, with none of what is added for somebody reading a refusal in a terminal.
fn refused_to_a_page(refusal: Refusal) -> Response {
    match refusal {
        Refusal::Unanswered { detail, .. } => Response::unanswered(detail),
        refusal => Response::failure(refusal.detail()),
    }
}

fn canvas_page(page: &proto::CanvasPage) -> Response {
    if page.daemon_id.is_empty() || page.pane_id.is_empty() {
        return Response::failure("a canvas page needs its daemon and pane IDs");
    }
    let daemon = DaemonId::new(&page.daemon_id);
    let canvas = PaneId::new(&page.pane_id);
    let read = session::read_canvas(&daemon, &canvas);
    relayed(read.and_then(|read| {
        let page = canvas::render(&read.document, session::canvas_policy())
            .map_err(|_| Refusal::Declined("canvas text must be UTF-8".into()))?;
        let identity = page
            .policy
            .bridge_enabled
            .then(|| session::canvas_bridge::identity(&daemon, &canvas))
            .flatten()
            .unwrap_or_default();
        Ok(Response {
            payload: Some(response::Payload::CanvasRendered(proto::CanvasRendered {
                revision: read.revision,
                kind: convert::canvas_kind(read.document.kind.into()).into(),
                html: page.html,
                url: page.url.unwrap_or_default(),
                load_schemes: page.policy.load_schemes.iter().map(ToString::to_string).collect(),
                external_link_schemes: page
                    .policy
                    .external_link_schemes
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                scripts_enabled: page.policy.scripts_enabled,
                allow_network: page.policy.allow_network,
                lockdown_mode: page.policy.lockdown_mode,
                bridge_enabled: page.policy.bridge_enabled,
                allow_navigation: page.policy.allow_navigation,
                persistent_store: page.policy.persistent_store,
                callsign: identity.callsign,
                opener: identity.opener,
                daemon: read.document.daemon,
            })),
        })
    }))
}

/// Types text into a pane and presses keys in it, named rather than focused.
fn send_to_pane(window: WindowId, send: &proto::SendToPane) -> Response {
    if let Err(refusal) = check_sent_keys(&send.keys) {
        return Response::failure(refusal);
    }
    // The keyboard never moves for this. Being sent something is not the same as being looked
    // at, and an agent telling two others what to do would otherwise pull the user's cursor
    // onto whichever it addressed last.
    let target = match target(window, &send.daemon_id, &send.pane_id) {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(pane) = target.pane.clone() else {
        return nothing_to_act_on(window, &target.daemon);
    };
    if let Err(why) = session::require_terminal(&target.daemon, &pane) {
        if send.when_idle || session::require_grid(&target.daemon, &pane).is_err() {
            return Response::failure(why);
        }
        // The type of a pane that holds rows says what became of it, so nothing is read back.
        let (text, keys) = (send.text.clone(), send.keys.clone());
        let done = session::send_to_pane(&target.daemon, &pane, text, keys, send.enter, send.force);
        return placed(done.map(|()| Response::ok()), &target);
    }
    if send.when_idle {
        if let Some(refusal) =
            pane_text::when_idle_conflict(send.keys.len(), send.append, send.confirm)
        {
            return Response::failure(refusal);
        }
        let held = session::send_when_idle(&target.daemon, &pane, send.text.clone());
        return placed(held.map(|()| Response::ok()), &target);
    }
    if pane_text::checks_prompt(&send.text, send.append) {
        let held = session::prompt_of(&target.daemon, &pane);
        if let Err(refusal) = pane_text::into_held_prompt(pane.as_str(), held.as_deref()) {
            return Response::failure(refusal);
        }
    }
    let readback = pane_text::Readback::for_send(send.confirm, send.keys.len(), send.enter);
    let before = readback.before(|rows| {
        session::read_pane(&target.daemon, &pane, Scope::Newest(rows)).map(|read| read.text)
    });
    let queued = session::send_to_pane(
        &target.daemon,
        &pane,
        send.text.clone(),
        send.keys.clone(),
        send.enter,
        send.force,
    );
    if let Err(refusal) = queued {
        return placed(Err(refusal), &target);
    }
    before.map_or_else(Response::ok, |before| read_back_send(&pane, send, readback, &before))
}

fn read_back_send(
    pane: &PaneId,
    send: &proto::SendToPane,
    readback: pane_text::Readback,
    before: &str,
) -> Response {
    let Some(daemon) = pane_holder(pane, &send.daemon_id) else {
        if !send.confirm {
            return Response::ok();
        }
        return Response::unanswered(format!(
            "what was sent went to pane {pane}, which then went away, so nothing could be read \
             back to confirm it. Whatever was sent may well have arrived; this is the \
             confirmation going missing, not the send."
        ));
    };
    let confirmed = pane_text::after_sending(
        readback,
        pane.as_str(),
        &send.text,
        before,
        |rows| session::read_pane(&daemon, pane, Scope::Newest(rows)).map(|read| read.text),
        || session::prompt_of(&daemon, pane),
    );
    match confirmed {
        Ok(()) => Response::ok(),
        Err(pane_text::Unconfirmed::Refused(refusal)) => Response::failure(refusal),
        Err(pane_text::Unconfirmed::Unknown(reason)) => Response::unanswered(reason),
    }
}

/// Grows a pane against its neighbour, by a step.
fn resize_pane(window: WindowId, resize: &proto::ResizePane) -> Response {
    let Some(direction) = Side::parse(&resize.direction) else {
        return Response::failure(format!(
            "the core does not know a direction called {:?}, so nothing was resized. They are \
             left, right, up and down.",
            resize.direction
        ));
    };
    // Zero is proto3's unset, and resizing a pane by nothing is not a thing anyone asks for,
    // so the two are safely the same answer. What a keystroke means by "unset" is the config
    // file's `resize_step`, and what that means by absent is the daemon's own step - resolved
    // here rather than in the shell, so a CLI asking for the same thing gets the same answer.
    //
    // Both measurements are taken along the axis the divider travels: a horizontal chord
    // divides by the cell's width and the region's width, a vertical one by their heights. The
    // cell asymmetry is the whole reason points are offered as a unit at all; the region
    // asymmetry is just which way the window happens to be shaped.
    let step = session::startup::feel().resize_step;
    let (cell, extent) = match direction {
        Side::Left | Side::Right => (resize.cell_width, resize.region_width),
        Side::Up | Side::Down => (resize.cell_height, resize.region_height),
    };
    let measured = |value: f32| (value > 0.0).then_some(value);
    let configured = step.and_then(|step| step.fraction(measured(cell), measured(extent)));
    if let Some(step) = step.filter(|_| configured.is_none()) {
        log::warn(
            "config.resizeStep.unmeasured",
            fields! {
                "step" => step,
                "direction" => direction.as_str(),
                "impact" => "this resize moved the daemon's own step instead of the distance the \
                              config file asked for",
                "detail" => "a distance becomes a divider position only against the size of a \
                              cell and the size of the region it is a share of, and this caller \
                              reported one of them as zero. A chord always reports both, so this \
                              is either a surface nothing has measured yet or a caller with no \
                              window at all.",
            },
        );
    }
    let fraction = (resize.amount > 0.0).then_some(resize.amount).or(configured);
    act(window, &resize.daemon_id, &resize.pane_id, Keyboard::Follows, |pane| {
        BackendIntent::ResizePane { pane, direction, fraction }
    })
}

/// The shell saying nothing is painting one of its panes any more.
///
/// The renderer's report, and one that may never come: the bridge's link closing usually says
/// so first (`session::bridge_ended`). A pane whose process is still alive had only its surface
/// rebuilt, so the wait for its bridge starts again; otherwise the bridge is taken to have ended
/// without saying why. The shell can say the bridge died, and it cannot say the pane did.
///
/// Always `Ok`. Nothing was asked for, so there is nothing to refuse.
fn bridge_exited(exited: &proto::BridgeExited) -> Response {
    session::bridge_exited(&exited.daemon_id, &exited.pane_id, exited.process_alive);
    Response::ok()
}

/// The shell acted on the number a view carried for a pane's bridge.
///
/// Always `Ok`, like the report of one exiting: it is an observation.
fn bridge_started(started: &proto::BridgeStarted) -> Response {
    session::bridge_started(&started.daemon_id, &started.pane_id, started.bridge_restarts);
    Response::ok()
}

fn attach_pane(window: WindowId, pane_id: &str) -> Response {
    match session::attach(window, pane_id) {
        Ok(pane) => Response {
            payload: Some(response::Payload::Attached(proto::Attached {
                link_socket_path: pane.link_path().to_string(),
                window: session::window_name(window),
            })),
        },
        Err(AttachError::Unreachable(detail)) => Response::failure(format!(
            "{} Nothing is known about this pane, so the window will render nothing.",
            ended(&detail)
        )),
        // Zeno's own answer to "then what is there", rather than the daemon's CLI. Somebody
        // who typed a Zeno command and got a refusal should not have to learn which daemon
        // is underneath it to act on one, and the schema-drift half of this belongs to
        // whoever is debugging Zeno - it is already a `mirror.entries_dropped` record.
        Err(AttachError::NoSuchPane { pane, held, dropped }) => {
            let panes = if held == 1 { "1 pane".to_string() } else { format!("{held} panes") };
            Response::failure(format!(
                "no pane called {pane} exists, so this window has nothing to show and would \
                 render and ignore the keyboard. The attached sessions hold {panes} \
                 between them - run `zeno` with no arguments to open onto them and see the \
                 list. {dropped} more could not be read, so if this id is one of those, the run \
                 log says what went unread."
            ))
        }
        Err(AttachError::NoChannel(detail)) => Response::failure(format!(
            "the core could not open a channel to this pane: {} Nothing typed into it \
             would reach it, so it would render and ignore the keyboard.",
            ended(&detail)
        )),
    }
}

/// Turns logging on and attaches whatever the config file names.
///
/// An empty log path is not a failure: it is what a release build asks for, and what the
/// shell sends when the user has not opted in. Logging is set up first so that the config
/// file's own account of itself has somewhere to go.
fn start(startup: &proto::Startup) -> Response {
    // Before the config, because applying one attaches the daemons it names and attaching a
    // local one may have to start it.
    session::startup::set_daemon_binary(&startup.daemon_path);
    session::startup::set_daemon_data(&startup.daemon_data_path);
    session::startup::set_remote_daemons(&startup.remote_daemons_path);
    // Before the config too, and for a sharper reason: applying a config attaches daemons,
    // attaching publishes, and a publish before this is one that would write the arrangement
    // out to nowhere - or worse, read it back after it had been replaced.
    session::set_state_path(&startup.state_path);
    // Before the config too, because applying one can start a daemon and the locale is part of
    // the environment that daemon is born with. Set after, it would reach the second launch.
    session::startup::set_platform_locale(&startup.locale);
    // Before the config for the same reason once more: applying one can start a daemon, and this
    // is part of the environment that daemon is born with - so a pane it spawns has `zeno` on
    // its PATH from the first one onwards.
    session::startup::set_commands_path(&startup.commands_path);
    session::startup::set_upgrade(&startup.upgrade_command, &startup.upgrade_refused);
    session::startup::set_daemon_records_path(&startup.daemon_records_path);
    session::telemetry::set_directory(&startup.telemetry_dir);

    if let Err(refusal) = start_logging(startup) {
        return *refusal;
    }
    // After logging, because the one line that says where this window is listening is the first
    // thing anybody reads when the CLI cannot find a window - and bound before the config,
    // because applying one can wait on a daemon starting. A caller that dials during that gets a
    // window with no daemons attached, which is the truth at that moment and says so: the health
    // in the answer is `disconnected` rather than the pane list merely being empty.
    command::listen(&startup.command_socket_path);
    // After listening, because the socket this window answers on is how another window tells it
    // is open - and one that failed to bind is a window nothing can reach, which is what it
    // should then look like. Before the config, because applying one attaches daemons.
    session::set_tab_holders(
        &startup.tab_holders_path,
        &startup.state_path,
        &command::listening_at().unwrap_or_default(),
    );
    session::lifecycle::set_show(&startup.show);
    apply_config(&startup.config_path, startup.config_may_be_absent);
    Response::ok()
}

/// Opens this run's log, or says why it could not be opened.
///
/// Separate from [`start`] so that everything after it in a launch is inside the record. An empty
/// path is success with nothing to do: it is what a release build asks for, and what every seam
/// test that names no log gets.
fn start_logging(startup: &proto::Startup) -> Result<(), Box<Response>> {
    if startup.log_path.is_empty() {
        return Ok(());
    }
    let Some(sink) = JsonLinesSink::open(&startup.log_path) else {
        return Err(Box::new(Response::failure(format!(
            "the core could not open {} for logging, so this run leaves no record. \
             Everything else works; a bug report from it will just be missing the timeline \
             that usually explains what happened. Check that the directory exists and is \
             writable.",
            startup.log_path
        ))));
    };
    let level = if startup.log_level.is_empty() {
        LogLevel::Debug
    } else {
        match LogLevel::parse(&startup.log_level) {
            Some(level) => level,
            None => {
                return Err(Box::new(Response::failure(format!(
                    "the core does not know a log level called {:?}, so logging stayed off \
                     and this run leaves no record. Valid levels are trace, debug, info, \
                     warn and error; check ZENO_LOG_LEVEL.",
                    startup.log_level
                ))));
            }
        }
    };
    let process =
        if startup.process.is_empty() { "app".to_string() } else { startup.process.clone() };
    log::install(Box::new(sink), process, level);

    // First record of the run, and the one a bug report is read against: which engine will
    // encode this session's keystrokes. libghostty-vt is reproduced from deps/ghostty.pin
    // rather than installed, so "the pin in the repo today" is not an answer about a run
    // from last week.
    log::info(
        "core.start",
        fields! {
            "vt_engine" => zeno_vt::engine_version().unwrap_or_else(|| "unknown".to_string()),
            // The other half of the same question: which daemon this run would start. A
            // window with no session behind it is nearly always one of these two being
            // absent, and both belong in the first record rather than in the failure.
            "daemon_binary" => if startup.daemon_path.is_empty() {
                "(none staged)".to_string()
            } else {
                startup.daemon_path.clone()
            },
        },
    );
    Ok(())
}

/// Reads the config file and starts following the daemons it names.
///
/// Reading is here rather than in the core because it is I/O, and the core's rule is that it
/// arrives through an edge. What comes back is a pure parse of the text, judged by the corpus.
///
/// Nothing here is fatal, and the response says nothing about it. A config that could not be
/// read leaves Zeno doing what a Zeno with no config does - find the daemon on this
/// machine - which is a working window, and the alternative is refusing to open one because a
/// file has a typo. What it must never be is silent, so each way of failing writes the line
/// that explains the window somebody is about to look at.
fn apply_config(path: &str, may_be_absent: bool) {
    session::startup::set_config_path(path, may_be_absent);
    if path.is_empty()
        || (may_be_absent && matches!(std::path::Path::new(path).try_exists(), Ok(false)))
    {
        let config = config::Config::default();
        session::set_daemon_settings(daemon_settings(&config, path), Vec::new());
        session::telemetry::configured(&config);
        // An empty SSH configuration still makes the local daemon own the workspace.
        session::attaching::follow_configured(&config);
        return;
    }
    let Some(config) = read_config(path, Reading::Launch) else {
        // Nobody can say what a file that did not read asked for, and it may have asked for a
        // page that runs nothing, so until it reads a canvas gets the row that allows nothing.
        session::set_canvas_policy(canvas::CanvasPolicyMode::NoScripts);
        session::machine_links::configure_without_config();
        return;
    };
    session::startup::set_config_path(path, false);
    log::info(
        "config.read",
        fields! {
            "path" => path.to_string(),
            "daemons" => config.daemons.len().to_string(),
            "option_as_alt" => config.input.option_as_alt.as_str(),
            "text_bindings" => config.input.text.len().to_string(),
        },
    );
    session::startup::set_bindings(config.bindings.clone());
    session::startup::set_pane_input(config.input.clone());
    session::startup::set_feel(config.feel);
    session::startup::set_appearance(config.appearance.clone());
    session::set_notifications(config.notifications);
    session::ssh_latency::set(config.ssh_latency);
    session::overlays::configure(config.plugin_ui.clone(), config.message_banners);
    announce_pane_animation(config.animation);
    session::set_open_urls(config.open_urls);
    session::set_release_track(config.release_track);
    session::set_canvas_policy(config.canvas_policy);
    session::quick_terminal::configure(config.quick_terminal);
    announce_global_hotkeys(&config);
    // Before following, so each daemon is told these the moment it is reached. Set after, a
    // pane opened in that moment would run last launch's shell.
    session::set_daemon_settings(daemon_settings(&config, path), config.links.clone());
    session::startup::set_configured_daemons(&config.daemons);
    session::telemetry::configured(&config);
    session::attaching::follow_configured(&config);
    // At launch only: `zeno pkg` writes config.toml itself, so updating at every reload
    // would reach the network at every save. The update goes first, so the refresh decides which
    // adapters to refresh from the harness directories the update leaves in use.
    let mut jobs = Vec::new();
    if config.packages.iter().any(|package| package.auto_update) {
        jobs.push(&crate::launch_job::PACKAGE_UPDATE);
    }
    if config.refresh_adapters_at_launch {
        jobs.push(&crate::launch_job::ADAPTER_REFRESH);
    }
    crate::launch_job::start(jobs, session::startup::commands_path().as_deref());
}

/// The Zeno home this app runs in, where packages are installed.
fn zeno_home() -> Option<std::path::PathBuf> {
    zeno_daemon_proto::install::zeno_home(|name| std::env::var(name).ok())
}

/// What `config` tells each daemon, with the Lua plugins beside the file at `path` and those of
/// the installed packages, which are read whenever the file is.
fn daemon_settings(config: &config::Config, path: &str) -> DaemonSettings {
    use zeno_daemon_client::config as pushing;

    const SCHEDULES_PROBLEM: &str = "config-schedule-source";
    let mut settings = DaemonSettings::from(config);
    let home = zeno_home();
    if let Some(directory) = std::path::Path::new(path).parent() {
        settings.plugin_code = pushing::plugins(config, directory, home.as_deref());
        for unread in &settings.plugin_code.unread {
            log::warn(
                "config.plugin_unread",
                fields! {
                    "problem" => unread.clone(),
                    "impact" => "every daemon runs the other plugins as pushed, and not this one: \
                                 a push replaces everything pushed before it",
                    "check" => "the file's permissions, then `zeno reload`",
                },
            );
        }
    }
    let disabled = std::env::var(pushing::DISABLE_SCHEDULES).as_deref() == Ok("1");
    match pushing::schedules(config, home.as_deref(), disabled) {
        Ok(schedules) => {
            session::problems::clear_problem(SCHEDULES_PROBLEM, "accepted");
            settings.config_schedules = schedules;
        }
        Err(why) => session::problems::raise_problem(SCHEDULES_PROBLEM, Severity::Warning, &why),
    }
    settings
}

/// The one problem key a config file can raise.
///
/// One rather than one per way of failing, because only one of them can be true at a time and
/// every one of them is fixed by the same act - editing the file until Zeno accepts it. Two
/// keys would mean each read had to remember to clear the other's, which is a thing to forget.
const CONFIG_PROBLEM: &str = "config";

/// The problem a saved config raises while it takes out or changes a daemon that stays attached.
const DAEMONS_PROBLEM: &str = "config.daemons";

/// Which of the two moments is reading the file.
///
/// The moments differ in what a failure means for the window, and that difference is real
/// enough to be worth saying in the log: at launch no configured daemon gets attached, on a
/// save nothing changes at all. Everything else about failing is the same.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Launch,
    Reload,
}

impl Reading {
    fn event(self, kind: &str) -> String {
        match self {
            Reading::Launch => format!("config.{kind}"),
            Reading::Reload => format!("config.reload.{kind}"),
        }
    }

    /// Records a reload that was refused. Nothing records at a launch that cannot read its
    /// config, since the file may be one that turns recording off.
    fn failed(self, code: usage::ErrorCode) {
        if self == Reading::Reload {
            session::telemetry::failed(usage::Subsystem::ConfigReload, code);
        }
    }

    /// What the window is left doing, which is the line an investigator reads first.
    fn impact(self) -> &'static str {
        match self {
            Reading::Launch => {
                "no daemon named in that file is attached, so the window shows only the daemon \
                 on this machine"
            }
            Reading::Reload => {
                "nothing changed; the window is still running its last valid settings, so \
                 this is a file to fix rather than a window to restart"
            }
        }
    }
}

/// Reads the config file, or says why not - and tells the person either way.
///
/// Shared by the launch and the reload because they have to fail identically. They used not
/// to: there were two copies of this parse, four log event names between them and two
/// hand-written impact lines, so anything either moment learned to do about a bad file had to
/// be learned twice. Raising a problem is exactly such a thing, and it would have landed in
/// one of them.
///
/// Every exit clears or raises `CONFIG_PROBLEM`, which is what makes the window's answer
/// track the file rather than track whichever read happened last. A file fixed after a
/// refusal clears it here, and that disappearance is the only confirmation anybody gets that
/// a save was accepted.
fn read_config(path: &str, reading: Reading) -> Option<config::Config> {
    let zeno_home = zeno_home();
    let home =
        std::env::var_os("HOME").filter(|home| !home.is_empty()).map(std::path::PathBuf::from);
    let built_in_plugins = session::startup::daemon_data().map(|data| data.join("plugins"));
    let around = config::Surroundings {
        zeno_home: zeno_home.as_deref(),
        home: home.as_deref(),
        built_in_plugins: built_in_plugins.as_deref(),
    };
    let read = config::read(path.as_ref(), &around);
    crate::ffi::emit(&proto::Event::new(event::Payload::ConfigRead(proto::ConfigRead {
        watched_config_paths: read
            .watched_paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
    })));
    match read.config {
        Err(config::ReadError::Root(error)) => {
            let detail = format!(
                "Zeno could not read its config file at {path}: {error}. \
                 Check that the path exists and is readable."
            );
            reading.failed(usage::ErrorCode::Unreadable);
            log::warn(
                &reading.event("unreadable"),
                fields! {
                    "path" => path.to_string(),
                    "detail" => error.to_string(),
                    "impact" => reading.impact(),
                    "check" => "whether the path exists and is readable; the shell only sends \
                                one it has already seen",
                },
            );
            session::problems::raise_problem(CONFIG_PROBLEM, Severity::Error, &detail);
            None
        }
        Ok(mut config) => {
            if config.refused_sections.is_empty() {
                session::problems::clear_problem(CONFIG_PROBLEM, "accepted");
            } else {
                keep_refused_sections(&mut config, path, reading);
                reading.failed(usage::ErrorCode::Invalid);
                if let Err(conflict) = config.check_quick_terminal_hotkey() {
                    raise_config_refusal(reading, &conflict);
                    return None;
                }
            }
            if crate::app_lock::is_alone() {
                crate::app_lock::keep_own_daemons(&mut config.daemons, zeno_home.as_deref());
            }
            for given_up in &config.given_up {
                let taken_by = match given_up.taken_by {
                    config::TakenBy::Text => "[text]",
                    config::TakenBy::Action(action) => action.as_str(),
                    config::TakenBy::PluginAction => "plugin action",
                };
                log::info(
                    "config.keymap.default_given_up",
                    fields! {
                        "action" => given_up.action.as_str(),
                        "key" => given_up.chord.key.as_str(),
                        "mods" => given_up.chord.modifiers.names().join("+"),
                        "taken_by" => taken_by,
                        "impact" => "the action keeps its menu item, without a shortcut",
                        "check" => "give the action a chord of its own in [keymap] to have both",
                    },
                );
            }
            Some(config)
        }
        Err(config::ReadError::Refused(refusal)) => {
            reading.failed(usage::ErrorCode::Invalid);
            log::warn(
                &reading.event("refused"),
                fields! {
                    "path" => path.to_string(),
                    "detail" => refusal.clone(),
                    "impact" => reading.impact(),
                },
            );
            raise_config_refusal(reading, &refusal);
            None
        }
    }
}

fn raise_config_refusal(reading: Reading, refusal: &str) {
    let outcome = match reading {
        Reading::Launch => "started with defaults",
        Reading::Reload => "kept its running settings",
    };
    let detail = format!("Zeno rejected the config file and {outcome}. {refusal}");
    session::problems::raise_problem(CONFIG_PROBLEM, Severity::Error, &detail);
}

/// Leaves each block the file's own refusal named as the window already had it, and says so: its
/// defaults at launch, which is what `config` already holds, and on a reload the block the
/// window was running, so a save that breaks `[keymap]` does not also take somebody's chords.
fn keep_refused_sections(config: &mut config::Config, path: &str, reading: Reading) {
    if reading == Reading::Reload {
        keep_chord_sections_together(config);
    }
    let kept = match reading {
        Reading::Launch => "its defaults",
        Reading::Reload => "what the window was already running",
    };
    for refused in &config.refused_sections {
        if reading == Reading::Reload {
            match refused.section {
                "keymap" => {
                    config.bindings = session::startup::bindings();
                    config.given_up.clear();
                }
                "text" => config.input.text = session::startup::pane_input().text,
                _ => {}
            }
        }
        log::warn(
            &reading.event("section_refused"),
            fields! {
                "path" => path.to_string(),
                "section" => refused.section,
                "detail" => refused.detail.clone(),
                "impact" => format!(
                    "[{}] is left at {kept}; every other setting in the file took effect",
                    refused.section
                ),
                "check" => "the line the detail names; `zeno config check` says whether the \
                            file now applies whole",
            },
        );
    }
    let details: Vec<String> = config
        .refused_sections
        .iter()
        .map(|refused| format!("[{}]: {}", refused.section, refused.detail))
        .collect();
    let sections: Vec<String> =
        config.refused_sections.iter().map(|refused| format!("[{}]", refused.section)).collect();
    session::problems::raise_problem(
        CONFIG_PROBLEM,
        Severity::Error,
        &format!(
            "The config file applied except for {}, which {} left at {kept}. {}",
            sections.join(" and "),
            if sections.len() == 1 { "is" } else { "are" },
            details.join(" ")
        ),
    );
}

/// On a reload, a refused `[keymap]` keeps the running `[text]` too, and the other way round. The
/// file's two blocks were checked against each other for chords both take, and a block kept as
/// running was not, so applying the other one could give one chord to two actions.
fn keep_chord_sections_together(config: &mut config::Config) {
    let refused = |name| config.refused_sections.iter().any(|refused| refused.section == name);
    let sibling = match (refused("keymap"), refused("text")) {
        (true, false) => Some(("text", "keymap")),
        (false, true) => Some(("keymap", "text")),
        _ => None,
    };
    if let Some((kept, because)) = sibling {
        config.refused_sections.push(config::RefusedSection {
            section: kept,
            detail: format!(
                "kept as it was running too, since its chords were checked only against the \
                 [{because}] the file holds"
            ),
        });
    }
}

/// Reads the config file again, and makes the window match it.
///
/// SSH links apply on reload. Removing or changing an attached local daemon waits for a
/// relaunch ([`session::attaching::follow_changed`]).
///
/// With no file there, the settings are the defaults, and the plugins beside it are read all the
/// same.
///
/// A refused file leaves the running configuration exactly as it was: the alternative is a window
/// running half of a file somebody is still editing. A refused `[keymap]` or `[text]` alone keeps
/// both blocks as they were running and applies the rest ([`keep_refused_sections`]).
fn reload_config(asked: proto::ReloadConfig) -> Response {
    let (path, may_be_absent) = session::startup::config_path();
    if path.is_empty() {
        log::info("config.reload.none", fields! {});
        return Response::ok();
    }
    let absent = may_be_absent && matches!(std::path::Path::new(&path).try_exists(), Ok(false));
    let read = if absent {
        session::problems::clear_problem(CONFIG_PROBLEM, "absent");
        Some(config::Config::default())
    } else {
        read_config(&path, Reading::Reload)
    };
    let Some(config) = read else {
        if asked.wait_for_plugins {
            return Response::failure(format!("could not read the configuration at {path}"));
        }
        return Response::ok();
    };
    session::startup::set_config_path(&path, absent);

    let settings = daemon_settings(&config, &path);
    let mut failures =
        if asked.wait_for_plugins { settings.plugin_code.unread.clone() } else { Vec::new() };
    let sent = session::update_daemon_settings(
        settings,
        config.links.clone(),
        !asked.automatic || asked.wait_for_plugins,
    );
    // Only attached local daemons may wait for a relaunch.
    let waiting = session::attaching::follow_changed(&config);
    if waiting.is_empty() {
        session::problems::clear_problem(DAEMONS_PROBLEM, "matches");
    } else {
        let named: Vec<String> = waiting.iter().map(session::attaching::described).collect();
        log::warn(
            "config.reload.daemons",
            fields! {
                "path" => path.clone(),
                "waiting" => named.join(", "),
                "impact" => "every other setting in the file took effect, and these daemons \
                             stay attached as they were until Zeno is relaunched",
                "check" => "relaunch to take them out or change them; detaching live would take \
                            the tabs of agents still running out of the window",
            },
        );
        session::problems::raise_problem(
            DAEMONS_PROBLEM,
            Severity::Warning,
            &format!(
                "The config no longer names {} as Zeno attached it, and taking a daemon out \
                 while Zeno runs would take the tabs of agents still running on it out of the \
                 window. So it stays attached, with its panes where they are, until Zeno is \
                 relaunched; a daemon added to the file is attached as soon as it is saved.",
                named.join(" or ")
            ),
        );
    }

    session::startup::set_bindings(config.bindings.clone());
    session::startup::set_feel(config.feel);
    session::startup::set_appearance(config.appearance.clone());
    session::set_notifications(config.notifications);
    session::ssh_latency::set(config.ssh_latency);
    session::overlays::configure(config.plugin_ui.clone(), config.message_banners);
    session::set_open_urls(config.open_urls);
    session::set_release_track(config.release_track);
    if session::set_canvas_policy(config.canvas_policy) {
        session::refetch_policy_canvases();
    }
    session::quick_terminal::configure(config.quick_terminal);
    announce_global_hotkeys(&config);
    // Recorded even though it is not acted on, so the next reload compares against this file
    // rather than reporting the same unapplied change forever.
    session::startup::set_configured_daemons(&config.daemons);
    session::telemetry::configured(&config);
    // Last of these, because it is the one that reaches into panes that already exist.
    session::reset_pane_input(&config.input);

    log::info(
        "config.reload.read",
        fields! {
            "path" => path,
            "absent" => absent,
            "option_as_alt" => config.input.option_as_alt.as_str(),
            "text_bindings" => config.input.text.len().to_string(),
        },
    );
    announce_bindings();
    announce_appearance();
    announce_pane_animation(config.animation);
    // The roster too, because a machine's color is on it and the file may have just chosen
    // one. Announced here rather than left to the next publish, so the agent list is right
    // when the save returns rather than whenever a daemon next says something.
    session::announce_rosters();
    if asked.wait_for_plugins {
        collect_plugin_reload_failures(sent, &mut failures);
        if !failures.is_empty() {
            return Response::failure(failures.join("\n"));
        }
    }
    match session::daemons_without_plugins() {
        older if older.is_empty() => Response::ok(),
        older => Response::noted(older.join("\n")),
    }
}

fn announce_pane_animation(animation: config::PaneAnimation) {
    use config::PaneAnimationStyle;
    use proto::pane_animation_settings::Style;

    let style = match animation.style {
        PaneAnimationStyle::Push => Style::Push,
        PaneAnimationStyle::Bloom => Style::Bloom,
        PaneAnimationStyle::Instant => Style::Instant,
    };
    crate::ffi::emit(&proto::Event::new(event::Payload::PaneAnimationSettings(
        proto::PaneAnimationSettings {
            style: style.into(),
            push_ms: animation.push_ms,
            bloom_ms: animation.bloom_ms,
        },
    )));
}

fn collect_plugin_reload_failures(
    sent: Vec<(DaemonId, zeno_daemon_client::control::Pending)>,
    failures: &mut Vec<String>,
) {
    use std::time::{Duration, Instant};
    use zeno_daemon_proto::{Outcome, PluginHealth, PluginSourceKind, answer::Detail};

    let deadline = Instant::now() + Duration::from_secs(10);
    for (daemon, pending) in sent {
        match pending.wait(deadline.saturating_duration_since(Instant::now())) {
            Ok(answer) if answer.outcome() != Outcome::Done => {
                failures.push(format!("{daemon}: {}", answer.reason));
            }
            Ok(answer) => {
                let Some(Detail::Plugins(plugins)) = answer.detail else {
                    failures.push(format!("{daemon}: the daemon did not report the reload"));
                    continue;
                };
                failures.extend(
                    plugins
                        .plugins
                        .iter()
                        .filter(|report| {
                            report.source() != PluginSourceKind::Builtin
                                && matches!(
                                    report.health(),
                                    PluginHealth::Failed | PluginHealth::NotLoaded
                                )
                        })
                        .map(|report| format!("{daemon}: {}: {}", report.name, report.problem)),
                );
            }
            Err(why) => failures.push(format!("{daemon}: {why}")),
        }
    }
}

fn write(record: proto::LogRecord) -> Response {
    let Some(level) = LogLevel::parse(&record.level) else {
        return Response::failure(format!(
            "the core does not know a log level called {:?}, so the {:?} record was \
             dropped. Whatever it was reporting is now invisible. The shell builds this \
             field from a fixed set, so this is a bug there rather than a configuration \
             problem.",
            record.level, record.event
        ));
    };
    // The map arrives unordered, as protobuf maps do, and records are sorted so that two
    // runs of the same code produce the same bytes.
    log::emit(level, &record.event, record.fields.into_iter().collect::<BTreeMap<_, _>>());
    Response::ok()
}
