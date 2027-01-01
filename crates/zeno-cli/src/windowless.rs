//! A window's questions about panes, answered by this machine's daemon when no window does.
//!
//! What agents are doing, what a pane printed, typing into one, and waiting on one are all the
//! daemon's to know: a window only relays them. So on a devenv with no window reachable, or in a
//! pane whose window has quit, these still work, against the daemon that holds the panes. The
//! answers are the window's own messages, built from the daemon's, so the same renderer prints
//! them and a caller reads the same thing either way. What only a window has - a tab arranged
//! across machines, places, the keyboard, what is on screen - is left out rather than made up.
//!
//! Every rule the window applies on the way is shared rather than copied: paging to a pane's
//! newest rows (`zeno_daemon_proto::pane_text`), counting rows and confirming a send
//! (`zeno_core::pane_text`), and which states a wait accepts (`zeno_core::AgentState`).

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zeno_core::canvas::{self, CanvasDocument, CanvasKind};
use zeno_core::composition::{DaemonId, Rect, ViewPane, ViewTree, places_in};
use zeno_core::daemons::{Census, Dial, Holding};
use zeno_core::mirror::backend::{Adapter, PaneId, SplitAxis};
use zeno_core::names::{Mint, Minter};
use zeno_core::pane_address::{self, Address, Candidate};
use zeno_core::pane_text::{self, PaneText, Scope};
use zeno_core::pane_type::PaneType;
use zeno_core::sentence::ended;
use zeno_core::{AgentState, Until};
use zeno_daemon_launch::records::read_directory;
use zeno_daemon_proto::{self as daemon_proto, ConnectionKind, connection, making};
use zeno_proto::{Request, Response, open_canvas, request, response};

use crate::dial::Ended;
use crate::{Trouble, daemon, environment};

/// How long a request to the daemon may take to be answered.
const PATIENCE: Duration = Duration::from_mins(1);

/// Whether this is a request the daemon can answer without a window.
///
/// A pane is made here only on this machine: which machine a window's `--daemon` name means is
/// the window's to know.
pub fn can_answer(request: &Request) -> bool {
    match &request.payload {
        Some(request::Payload::SplitPane(split)) => {
            split.daemon_id.is_empty() && split.new_pane_daemon_id.is_empty()
        }
        Some(request::Payload::OpenCanvas(_)) => canvas_needs_window(request).is_none(),
        Some(request::Payload::WriteCanvas(write)) => !is_url(write.document.as_ref()),
        payload => matches!(
            payload,
            Some(
                request::Payload::ReadWindow(_)
                    | request::Payload::ReadPane(_)
                    | request::Payload::FindPane(_)
                    | request::Payload::CapturePane(_)
                    | request::Payload::ReadCanvas(_)
                    | request::Payload::EmitCanvas(_)
                    | request::Payload::SendToPane(_)
                    | request::Payload::WatchPanes(_)
                    | request::Payload::CompactPane(_)
                    | request::Payload::ClearAgent(_)
                    | request::Payload::MarkUnread(_)
                    | request::Payload::MarkSeen(_)
                    | request::Payload::PaneCompaction(_)
                    | request::Payload::SetPanePluginSettings(_)
                    | request::Payload::RestartAgent(_)
                    | request::Payload::HidePane(_)
                    | request::Payload::ShowPane(_)
                    | request::Payload::SetFloatingPane(_)
                    | request::Payload::ShowHelpers(_)
                    | request::Payload::HideHelpers(_)
                    | request::Payload::AdoptHelpers(_)
                    | request::Payload::QuietPane(_)
                    | request::Payload::RenamePane(_)
                    | request::Payload::SetPaneColor(_)
                    | request::Payload::ClosePane(_)
                    | request::Payload::CloseAfterTurn(_)
                    | request::Payload::ReopenPane(_)
                    | request::Payload::ReadClosedPanes(_)
                    | request::Payload::ReadDaemons(_)
            )
        ),
    }
}

/// What a request not answered by a window came to.
#[derive(Debug)]
pub enum Answered {
    /// The window's own answer, for the renderer every window answer goes through.
    Response(Box<Response>),
    /// What the daemon holds, which only a window could lay out: printed by
    /// [`crate::render::daemon_window`].
    Window { window: Box<zeno_proto::Window>, socket: String },
}

/// Answers `request` from this machine's daemon.
#[expect(clippy::too_many_lines, reason = "one arm per windowless command")]
pub fn ask(request: &Request, environment: &BTreeMap<String, String>) -> Result<Answered, Trouble> {
    // About the machine rather than any one daemon, so it needs no socket of this machine's own.
    if let Some(request::Payload::ReadDaemons(_)) = &request.payload {
        return Ok(Answered::Response(Box::new(read_daemons(environment))));
    }
    if let Some(reason) = canvas_needs_window(request) {
        return Err(Trouble::Refused(reason.into()));
    }
    let socket = daemon::socket_or_refusal(environment)?;
    let needs_source = matches!(
        &request.payload,
        Some(request::Payload::OpenCanvas(open))
            if matches!(open.placement, Some(open_canvas::Placement::NewTab(_)))
    );
    let mut request = request.clone();
    let mut held = None;
    if let Some(payload) = request.payload.as_mut() {
        let terminal = terminal_request(payload);
        let mut typed = zeno_proto::typed_panes(payload);
        if typed.iter().any(|pane| !pane.is_empty()) {
            let current = snapshot(&socket)?;
            addressed(&mut typed, &current)?;
            if terminal {
                refuse_unknown_terminal(&current, &typed)?;
            }
            held = needs_source.then_some(current);
        }
    }
    let respond = |response| Ok(Answered::Response(Box::new(response)));
    match &request.payload {
        Some(request::Payload::ReadWindow(read)) => {
            let snapshot = snapshot(&socket)?;
            let mut window = window_of(&snapshot, &socket);
            if read.layout {
                lay_out(&mut window, &snapshot, &socket);
            }
            Ok(Answered::Window { window: Box::new(window), socket: socket.display().to_string() })
        }
        Some(request::Payload::ReadPane(read)) => {
            let pane = named(&read.pane_id, "read")?;
            let scope = if read.turn { Scope::Turn } else { Scope::Newest(read.rows) };
            respond(match read_pane(&socket, pane, scope) {
                Ok(read) => Response {
                    payload: Some(response::Payload::PaneText(zeno_proto::PaneText {
                        rows: u32::try_from(pane_text::rows_of(&read.text).len())
                            .unwrap_or(u32::MAX),
                        text: read.text,
                        truncated: read.truncated,
                        turn: read.turn,
                    })),
                },
                Err(refusal) => failure(refusal),
            })
        }
        Some(request::Payload::FindPane(find)) => {
            let pane = named(&find.pane_id, "search")?;
            respond(find_pane(&socket, pane, &find.text)?)
        }
        Some(request::Payload::CapturePane(capture)) => {
            let pane = named(&capture.pane_id, "capture")?;
            let base = (!capture.base.is_empty()).then_some(capture.base.as_str());
            respond(match capture_pane(&socket, pane, base) {
                Ok(capture) => Response {
                    payload: Some(response::Payload::PaneCapture(zeno_proto::PaneCapture {
                        capture,
                    })),
                },
                Err(refusal) => failure(refusal),
            })
        }
        Some(request::Payload::SetFloatingPane(set)) => respond(set_floating(&socket, set)?),
        Some(request::Payload::SendToPane(send)) if send.when_idle => {
            let pane = named(&send.pane_id, "sent")?;
            respond(send_when_idle(&socket, pane, send)?)
        }
        Some(request::Payload::SendToPane(send)) => {
            let pane = named(&send.pane_id, "sent")?;
            respond(send_to_pane(&socket, pane, send))
        }
        Some(request::Payload::CompactPane(compact)) => {
            let pane = named(&compact.pane_id, "compacted")?;
            respond(compact_pane(&socket, pane, compact)?)
        }
        Some(request::Payload::ClearAgent(clear)) => {
            let pane = named(&clear.pane_id, "cleared")?;
            respond(clear_pane(&socket, pane, clear)?)
        }
        Some(request::Payload::MarkUnread(mark)) => {
            let pane = named(&mark.pane_id, "marked unread")?;
            respond(mark_unread(&socket, pane)?)
        }
        Some(request::Payload::MarkSeen(mark)) => {
            let pane = named(&mark.pane_id, "marked seen")?;
            respond(mark_seen(&socket, pane)?)
        }
        Some(request::Payload::RestartAgent(restart)) => {
            let pane = named(&restart.pane_id, "restarted")?;
            respond(restart_agent(&socket, pane, restart)?)
        }
        // With no window there is no keyboard to move, so `take_focus` asks for nothing here, and
        // a tab the pane needs joins the next window that opens.
        Some(request::Payload::ReopenPane(reopen)) => respond(reopen_pane(&socket, &reopen.pane)?),
        Some(request::Payload::ReadClosedPanes(_)) => respond(closed_panes(&snapshot(&socket)?)),
        Some(request::Payload::HidePane(hide)) => {
            let pane = named(&hide.pane_id, "hidden")?;
            respond(hide_pane(&socket, pane)?)
        }
        // With no window there is no keyboard to move, so `take_focus` asks for nothing here: the
        // helpers are shown, and join the next window that opens.
        Some(request::Payload::ShowHelpers(show)) => {
            let parent = named(&show.pane_id, "shown")?;
            respond(helpers_hidden(&socket, parent, false)?)
        }
        Some(request::Payload::HideHelpers(hide)) => {
            let parent = named(&hide.pane_id, "hidden")?;
            respond(helpers_hidden(&socket, parent, true)?)
        }
        Some(request::Payload::AdoptHelpers(adopt)) => respond(adopt_helpers(&socket, adopt)?),
        // With no window there is no keyboard to move, so `take_focus` asks for nothing here: the
        // pane is shown, and joins the next window that opens.
        Some(request::Payload::ShowPane(show)) => {
            let pane = named(&show.pane_id, "shown")?;
            respond(show_pane(&socket, pane)?)
        }
        Some(request::Payload::PaneCompaction(set)) => {
            let pane = named(&set.pane_id, "read")?;
            respond(pane_compaction(&socket, pane)?)
        }
        Some(request::Payload::SetPanePluginSettings(set)) => {
            let pane = named(&set.pane_id, "changed")?;
            respond(set_pane_plugin_settings(&socket, pane, set)?)
        }
        Some(request::Payload::QuietPane(quiet)) => {
            let pane = named(&quiet.pane_id, "made quiet")?;
            respond(quiet_pane(&socket, pane, quiet.quiet)?)
        }
        Some(request::Payload::RenamePane(rename)) => {
            let pane = named(&rename.pane_id, "renamed")?;
            respond(rename_pane(&socket, pane, &rename.name)?)
        }
        Some(request::Payload::SetPaneColor(set)) => {
            let pane = named(&set.pane_id, "colored")?;
            respond(set_pane_color(&socket, pane, &set.color)?)
        }
        Some(request::Payload::ClosePane(close) | request::Payload::CloseAfterTurn(close)) => {
            let pane = named(&close.pane_id, "closed")?;
            let after_turn = matches!(&request.payload, Some(request::Payload::CloseAfterTurn(_)));
            respond(close_pane(&socket, pane, &request.from_pane, after_turn)?)
        }
        Some(request::Payload::OpenCanvas(open)) => {
            let from = caller(&request, environment);
            respond(open_canvas(&socket, open, from, held.as_ref())?)
        }
        Some(request::Payload::WriteCanvas(write)) => {
            let from = caller(&request, environment);
            let pane = canvas_pane(&socket, &write.pane_id, from)?;
            respond(write_canvas(&socket, pane, write.document.clone())?)
        }
        Some(request::Payload::EmitCanvas(asked)) => {
            let from = caller(&request, environment);
            let pane = canvas_pane(&socket, &asked.pane_id, from)?;
            let emit = daemon_proto::EmitCanvas {
                pane,
                name: asked.name.clone(),
                data_json: asked.data_json.clone(),
            };
            let answer = asked_of_one_since(
                &socket,
                pane_service(daemon_proto::pane_request::Request::EmitCanvas(emit)),
                daemon_proto::version::CANVAS_EVENTS,
                "send an event to a canvas",
            )?;
            respond(if answer.outcome() == daemon_proto::Outcome::Done {
                Response::ok()
            } else {
                failure(answer.reason)
            })
        }
        Some(request::Payload::ReadCanvas(read)) => {
            let from = caller(&request, environment);
            let pane = canvas_pane(&socket, &read.pane_id, from)?;
            respond(read_canvas(&socket, pane)?)
        }
        Some(request::Payload::SplitPane(split)) => {
            respond(make_pane(&socket, split, environment)?)
        }
        _ => Err(Trouble::Refused(
            "this asks something only a window can answer, and no window answered. That is a bug \
             in zeno: nothing else should have been sent here."
                .to_string(),
        )),
    }
}

fn terminal_request(payload: &request::Payload) -> bool {
    matches!(
        payload,
        request::Payload::ReadPane(_)
            | request::Payload::FindPane(_)
            | request::Payload::CapturePane(_)
            | request::Payload::SendToPane(_)
            | request::Payload::CompactPane(_)
            | request::Payload::ClearAgent(_)
            | request::Payload::MarkUnread(_)
            | request::Payload::MarkSeen(_)
            | request::Payload::RestartAgent(_)
    )
}

fn refuse_unknown_terminal(
    snapshot: &daemon_proto::Snapshot,
    panes: &[&mut String],
) -> Result<(), Trouble> {
    if let Some(pane) = snapshot
        .panes
        .iter()
        .find(|pane| pane.kind.is_none() && panes.iter().any(|id| **id == pane.pane))
    {
        let name = pane.name_or_callsign().unwrap_or(&pane.pane);
        return Err(Trouble::Refused(format!("pane {name} has an unknown kind")));
    }
    Ok(())
}

/// What an open window says to floating a pane that floats over it.
pub(crate) const FLOATS_OVER_ITS_WINDOW: &str = "the pane already floats over its window";

/// Whether this daemon holds `pane` and it floats over a window, whichever daemon keeps that one.
pub(crate) fn floats_over_a_window(socket: &Path, pane: &str) -> Result<bool, Trouble> {
    let held = snapshot(socket)?.panes;
    Ok(held.iter().any(|held| held.pane == pane && held.window_float.is_some()))
}

/// Where a pane floated over the tab holding `beside` goes: the next place free of the panes
/// floating there, and of those over the window holding the tab where this daemon keeps it.
fn float_place(held: Option<&daemon_proto::Snapshot>, beside: &str) -> zeno_core::floating::Bounds {
    let tab = held.and_then(|held| tab_holding(held, beside));
    let window = held.zip(tab).and_then(|(held, tab)| {
        let windows = &held.workspace.as_ref()?.windows;
        windows.iter().find(|window| window.tabs.iter().any(|held| held.id == tab.tab))
    });
    let over_tab =
        tab.and_then(|tab| tab.floating.as_ref()).into_iter().flat_map(|held| &held.panes);
    let over_window = window.into_iter().flat_map(|window| &window.floating);
    let taken = over_tab.map(|float| float.bounds).chain(over_window.map(|float| float.bounds));
    zeno_core::floating::Bounds::for_new(taken.flatten().map(daemon_proto::floating::read_bounds))
}

/// Raises or lowers a pane among the ones floating over its window.
pub(crate) fn restack(
    socket: &Path,
    daemon: &str,
    pane: &str,
    position: i32,
) -> Result<Response, Trouble> {
    use daemon_proto::workspace_request::{Ask, SetFloat, set_float::Change};
    let position = match zeno_proto::StackPosition::try_from(position) {
        Ok(zeno_proto::StackPosition::Front) => daemon_proto::StackPosition::Front,
        Ok(zeno_proto::StackPosition::Back) => daemon_proto::StackPosition::Back,
        _ => return Ok(failure(NO_STACK_POSITION.to_string())),
    };
    let ask = Ask::SetFloat(SetFloat {
        daemon: daemon.to_string(),
        pane_id: pane.to_string(),
        change: Some(Change::StackPosition(position.into())),
    });
    let request =
        daemon_proto::session_request::Request::Workspace(daemon_proto::WorkspaceRequest {
            base_rev: None,
            ask: Some(ask),
        });
    asked_of_one_since(
        socket,
        daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(request),
        }),
        daemon_proto::version::WORKSPACE,
        "arrange a pane floating over its window",
    )
    .map(changed)
}

const NO_STACK_POSITION: &str = "choose the front or back of the stack";

fn set_floating(socket: &Path, set: &zeno_proto::SetFloatingPane) -> Result<Response, Trouble> {
    use zeno_core::floating::{Bounds, Change, StackPosition};
    use zeno_proto::set_floating_pane::Change as Asked;

    let pane = named(&set.pane_id, "arranged")?;
    let change = match &set.change {
        Some(Asked::Float(_)) => {
            let held = snapshot(socket)?;
            Change::Float(float_place(Some(&held), pane))
        }
        Some(Asked::Tile(_)) => Change::Tile,
        Some(Asked::Bounds(bounds)) => Change::Bounds(Bounds {
            x_fraction: bounds.x_fraction,
            y_fraction: bounds.y_fraction,
            width_fraction: bounds.width_fraction,
            height_fraction: bounds.height_fraction,
        }),
        Some(Asked::Minimized(minimized)) => Change::Minimized(*minimized),
        Some(Asked::StackPosition(position)) => {
            match zeno_proto::StackPosition::try_from(*position) {
                Ok(zeno_proto::StackPosition::Front) => Change::StackPosition(StackPosition::Front),
                Ok(zeno_proto::StackPosition::Back) => Change::StackPosition(StackPosition::Back),
                _ => return Ok(failure(NO_STACK_POSITION.to_string())),
            }
        }
        None => return Ok(failure("the request carries no floating change".to_string())),
    };
    // A pane floating over a window has its place kept by the daemon of the machine the app runs
    // on, so on this one there is nothing to arrange.
    if floats_over_a_window(socket, pane)? {
        return Ok(failure(if matches!(change, Change::Float(_)) {
            FLOATS_OVER_ITS_WINDOW.to_string()
        } else {
            format!(
                "pane {pane} floats over a window that the machine running Zeno's app keeps, so \
                 change where it floats from that machine"
            )
        }));
    }
    let tab = (!set.tab_id.is_empty()).then(|| set.tab_id.clone());
    let request = daemon_proto::floating::floating_request(pane.to_string(), tab, change);
    asked_of_one_since(
        socket,
        pane_service(request),
        daemon_proto::version::FLOATING_PANES,
        "arrange floating panes",
    )
    .map(changed)
}

/// Puts each pane's id in place of a name or callsign typed for it (`otter`), among the panes this daemon
/// holds, the way a window does (`zeno_core::pane_address`). The machine in `otter@<machine>`
/// is this one's host name, which is what `zeno window` says with no window.
fn addressed(typed: &mut [&mut String], snapshot: &daemon_proto::Snapshot) -> Result<(), Trouble> {
    let machine = this_machine();
    let candidates: Vec<Candidate<'_>> = snapshot
        .panes
        .iter()
        .map(|pane| Candidate {
            pane: &pane.pane,
            name: pane.name_or_callsign(),
            callsign: pane.callsign.as_deref().filter(|word| !word.is_empty()),
            machine: &machine,
            former: &pane.former_names,
        })
        .collect();
    for pane in typed.iter_mut() {
        match pane_address::resolve(pane, &candidates) {
            Address::Pane(id) => **pane = id,
            Address::AsTyped => {}
            Address::Ambiguous(why) | Address::Renamed(why) => return Err(Trouble::Refused(why)),
        }
    }
    Ok(())
}

/// A pane's name, or a refusal for the pane a window's keyboard is on, which there is none of.
fn named<'a>(pane: &'a str, done: &str) -> Result<&'a str, Trouble> {
    if pane.is_empty() {
        return Err(Trouble::Refused(format!(
            "no window answered, so no pane has a keyboard for this to mean, and nothing was \
             {done}. Name the pane with --pane; `zeno window` lists them."
        )));
    }
    Ok(pane)
}

fn failure(reason: String) -> Response {
    Response::failure(reason)
}

fn ok() -> Response {
    Response { payload: Some(response::Payload::Ok(zeno_proto::Ok::default())) }
}

/// The refusal for a pane this daemon does not hold, saying what was not `done` to it.
fn not_held(socket: &Path, pane: &str, done: &str) -> Response {
    failure(not_held_said(socket, pane, done))
}

fn not_held_said(socket: &Path, pane: &str, done: &str) -> String {
    format!(
        "the zeno-daemon at {} holds no pane called {pane}, so nothing was {done}. Either it \
         closed, or the name is from another machine - `zeno window` lists the panes this one \
         has.",
        socket.display()
    )
}

fn pane_service(request: daemon_proto::pane_request::Request) -> daemon_proto::request::Service {
    daemon_proto::request::Service::Pane(daemon_proto::PaneRequest { request: Some(request) })
}

// ---------------------------------------------------------------------------------------------
// Asking the daemon

/// One request on a control connection of its own, and its answer.
fn asked(
    socket: &Path,
    service: daemon_proto::request::Service,
) -> Result<daemon_proto::Answer, Trouble> {
    let stream = daemon::connect(socket, ConnectionKind::Control)?;
    answered(stream, socket, service)
}

/// [`asked`], of a daemon that keeps hidden tabs and quiet panes, refusing `what` for an older
/// one, which would drop both without a word.
fn asked_of_one_that_hides(
    socket: &Path,
    service: daemon_proto::request::Service,
    what: &str,
) -> Result<daemon_proto::Answer, Trouble> {
    asked_of_one_since(socket, service, daemon_proto::version::HIDDEN_AND_QUIET, what)
}

/// [`asked`], of a daemon that speaks protocol minor `since` or later, refusing `what` for an
/// older one, which would drop the field that asks for it without a word.
fn asked_of_one_since(
    socket: &Path,
    service: daemon_proto::request::Service,
    since: u32,
    what: &str,
) -> Result<daemon_proto::Answer, Trouble> {
    let (stream, welcome) = daemon::connect_welcomed(socket, ConnectionKind::Control)?;
    if let Some(refused) = daemon_proto::version::too_old(
        daemon::OURS,
        welcome.protocol.as_ref(),
        since,
        what,
        "changed",
    ) {
        return Err(Trouble::Refused(refused));
    }
    answered(stream, socket, service)
}

/// Sends one request on `stream` and waits for its answer.
pub(crate) fn answered(
    stream: UnixStream,
    socket: &Path,
    service: daemon_proto::request::Service,
) -> Result<daemon_proto::Answer, Trouble> {
    answered_within(stream, socket, service, PATIENCE)
}

/// [`answered`], giving up on an answer that has not come within `patience`.
pub(crate) fn answered_within(
    mut stream: UnixStream,
    socket: &Path,
    service: daemon_proto::request::Service,
    patience: Duration,
) -> Result<daemon_proto::Answer, Trouble> {
    daemon::send(&mut stream, socket, &daemon_proto::Request { id: 1, service: Some(service) })?;
    daemon::answer_within(&mut stream, socket, Some(patience))
}

fn snapshot(socket: &Path) -> Result<daemon_proto::Snapshot, Trouble> {
    snapshot_within(socket, PATIENCE)
}

/// [`snapshot`], giving up on a daemon that has not answered within `patience`.
fn snapshot_within(socket: &Path, patience: Duration) -> Result<daemon_proto::Snapshot, Trouble> {
    let stream = daemon::connect(socket, ConnectionKind::Control)?;
    let asked = answered_within(
        stream,
        socket,
        daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(daemon_proto::session_request::Request::Snapshot(
                daemon_proto::session_request::Snapshot {},
            )),
        }),
        patience,
    )?;
    match asked.detail {
        Some(daemon_proto::answer::Detail::Snapshot(snapshot)) => Ok(snapshot),
        _ => Err(Trouble::Refused(format!(
            "the zeno-daemon at {} answered a snapshot with none ({}). That is a bug in the \
             daemon.",
            socket.display(),
            asked.reason
        ))),
    }
}

/// A pane's last rows or its agent's last turn, read and cut the way a window does.
fn read_pane(socket: &Path, pane: &str, scope: Scope) -> Result<PaneText, String> {
    match scope {
        Scope::Newest(rows) => {
            let newest = daemon_proto::pane_text::newest(rows, |first_row, last| {
                read_page(socket, pane, first_row, last, false)
            })?;
            Ok(PaneText { text: newest.text, truncated: newest.truncated, turn: false }.tail(rows))
        }
        Scope::Turn => match daemon_proto::pane_text::turn(|| read_page(socket, pane, 0, 0, true))?
        {
            Some(turn) => {
                Ok(PaneText { text: turn.text, truncated: turn.truncated, turn: true }.tail(0))
            }
            None => Err(format!(
                "the zeno-daemon at {} predates reading what a pane's agent printed in its \
                 last turn, and read something else; read the newest rows with --rows instead",
                socket.display()
            )),
        },
    }
}

fn find_pane(socket: &Path, pane: &str, text: &str) -> Result<Response, Trouble> {
    use daemon_proto::{answer::Detail, pane_request};

    let answer = asked_of_one_since(
        socket,
        pane_service(pane_request::Request::Find(pane_request::Find {
            pane: pane.to_string(),
            text: text.to_string(),
        })),
        daemon_proto::version::PANE_SEARCH,
        "search a pane's history",
    )?;
    match answer.detail {
        Some(Detail::PaneMatches(matches)) => Ok(Response {
            payload: Some(response::Payload::PaneMatches(zeno_proto::PaneMatches {
                rows: matches.rows,
                alternate: matches.alternate,
            })),
        }),
        _ if answer.outcome() == daemon_proto::Outcome::NotThere => {
            Ok(not_held(socket, pane, "searched"))
        }
        _ if !answer.reason.is_empty() => Ok(failure(answer.reason)),
        _ => Err(Trouble::Refused("the daemon did not return pane search results".into())),
    }
}

/// What the prompt of a pane's agent holds, as the daemon reads it, as the window asks it:
/// nothing when it is empty, cannot be read, or the daemon cannot be asked, since this only ever
/// holds a send back.
fn prompt_of(socket: &Path, pane: &str) -> Option<String> {
    let read = daemon_proto::pane_request::Read {
        pane: pane.to_string(),
        last: 1,
        prompt: true,
        ..daemon_proto::pane_request::Read::default()
    };
    let service = daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
        request: Some(daemon_proto::pane_request::Request::Read(read)),
    });
    match asked(socket, service).ok()?.detail {
        Some(daemon_proto::answer::Detail::Text(text)) => text.prompt,
        _ => None,
    }
}

/// One page of a pane's text from the daemon, as [`daemon_proto::pane_request::Read`] asks.
fn read_page(
    socket: &Path,
    pane: &str,
    first_row: u64,
    last: u32,
    turn: bool,
) -> Result<daemon_proto::PaneText, String> {
    let answer = asked(
        socket,
        daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
            request: Some(daemon_proto::pane_request::Request::Read(
                daemon_proto::pane_request::Read {
                    pane: pane.to_string(),
                    first_row,
                    rows: 0,
                    last,
                    turn,
                    prompt: false,
                },
            )),
        }),
    )
    .map_err(|trouble| trouble.detail().to_string())?;
    match answer.detail {
        Some(daemon_proto::answer::Detail::Text(text)) => Ok(text),
        _ if answer.outcome() == daemon_proto::Outcome::NotThere => {
            Err(not_held_said(socket, pane, "read"))
        }
        _ => Err(format!(
            "the zeno-daemon at {} would not read pane {pane}: {}",
            socket.display(),
            answer.reason
        )),
    }
}

/// A pane's screen as the daemon captured it, encoded as the window relays it.
fn capture_pane(socket: &Path, pane: &str, base: Option<&str>) -> Result<Vec<u8>, String> {
    let answer = asked_of_one_since(
        socket,
        daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
            request: Some(daemon_proto::pane_request::Request::Capture(
                daemon_proto::pane_request::Capture {
                    pane: pane.to_string(),
                    base: base.map(str::to_string),
                },
            )),
        }),
        daemon_proto::version::CAPTURES,
        "capture a pane's screen",
    )
    .map_err(|trouble| trouble.detail().to_string())?;
    match answer.detail {
        Some(daemon_proto::answer::Detail::Capture(capture)) => {
            Ok(prost::Message::encode_to_vec(&capture))
        }
        _ if answer.outcome() == daemon_proto::Outcome::NotThere => {
            Err(not_held_said(socket, pane, "capture"))
        }
        _ => Err(format!(
            "the zeno-daemon at {} would not capture pane {pane}: {}",
            socket.display(),
            answer.reason
        )),
    }
}

/// Types into a pane by the daemon's answered send, then confirms it by reading back when asked
/// to - as the window does, by the same rule. A send the daemon could not queue is refused, with
/// its reason, rather than reported sent.
///
/// What goes to the daemon is the request's own text, keys and Return, untouched: the window
/// hands its daemon the same three, so a harness cannot tell which of the two sent it.
fn send_to_pane(socket: &Path, pane: &str, send: &zeno_proto::SendToPane) -> Response {
    // Asked first for the wording a window refuses an unknown name with.
    let holds_rows = match snapshot(socket) {
        Ok(snapshot) => match snapshot.panes.iter().find(|held| held.pane == pane) {
            Some(held) => matches!(held.kind, Some(daemon_proto::pane::Kind::Rows(_))),
            None => return not_held(socket, pane, "sent"),
        },
        Err(trouble) => return failure(trouble.detail().to_string()),
    };
    let read = |rows| read_pane(socket, pane, Scope::Newest(rows)).map(|read| read.text);
    let prompt = || prompt_of(socket, pane);
    let typed = || {
        let taken = type_send(socket, pane, send).map_err(|trouble| match trouble {
            // Sent, and then the answer was lost, so it may well have been typed.
            Trouble::Unanswered(why) => pane_text::Unconfirmed::Unknown(format!(
                "{} The send may have been typed into pane {pane}; read the pane before \
                 sending it again.",
                ended(&why)
            )),
            refused => pane_text::Unconfirmed::Refused(refused.detail().to_string()),
        })?;
        match taken {
            Typed::Taken => Ok(()),
            Typed::Queued(why) => Err(pane_text::Unconfirmed::Unknown(why)),
        }
    };
    let outcome = if holds_rows {
        // The pane's type says what became of it, so nothing is read back.
        typed()
    } else {
        let readback = pane_text::Readback::for_send(send.confirm, send.keys.len(), send.enter);
        pane_text::send(pane, &send.text, send.append, readback, prompt, read, typed)
    };
    match outcome {
        Ok(()) => ok(),
        Err(pane_text::Unconfirmed::Refused(refusal)) => failure(refusal),
        Err(pane_text::Unconfirmed::Unknown(reason)) => Response::unanswered(reason),
    }
}

/// Has the daemon hold a send until the agent in `pane` is idle at an empty prompt, as the window
/// asks it to.
fn send_when_idle(
    socket: &Path,
    pane: &str,
    send: &zeno_proto::SendToPane,
) -> Result<Response, Trouble> {
    if let Some(refusal) = pane_text::when_idle_conflict(send.keys.len(), send.append, send.confirm)
    {
        return Ok(failure(refusal));
    }
    let service =
        pane_service(daemon_proto::pane_request::Request::Send(daemon_proto::pane_request::Send {
            pane: pane.to_string(),
            text: send.text.clone(),
            keys: Vec::new(),
            enter: true,
            when_idle: true,
            ..Default::default()
        }));
    let since = daemon_proto::version::SENDS_WHEN_IDLE;
    let answer =
        asked_of_one_since(socket, service, since, "hold a send until the pane's agent is idle")?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::Done => ok(),
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "sent"),
        _ => failure(answer.reason),
    })
}

/// What the daemon says of a send it took.
enum Typed {
    Taken,
    /// The type of a pane that holds rows has not come to it yet, for this reason.
    Queued(String),
}

/// Types the send into `pane`, refused when the daemon says nothing was typed.
fn type_send(socket: &Path, pane: &str, send: &zeno_proto::SendToPane) -> Result<Typed, Trouble> {
    let (stream, welcome) = daemon::connect_welcomed(socket, ConnectionKind::Control)?;
    let unguarded = daemon_proto::version::too_old(
        daemon::OURS,
        welcome.protocol.as_ref(),
        daemon_proto::version::GUARDED_SENDS,
        "check canonical input",
        "sent",
    );
    if !send.force
        && send.text.len() >= pane_text::MIN_CANONICAL_LINE_BYTES
        && let Some(refusal) = &unguarded
    {
        return Err(Trouble::Refused(format!("{refusal} Use --force to send without checking.")));
    }
    let answers_sends = daemon_proto::version::too_old(
        daemon::OURS,
        welcome.protocol.as_ref(),
        daemon_proto::version::SENDS_ANSWERED,
        "answer a send",
        "sent",
    )
    .is_none();
    if !answers_sends {
        return type_send_unanswered(socket, pane, send).map(|()| Typed::Taken);
    }
    let service =
        pane_service(daemon_proto::pane_request::Request::Send(daemon_proto::pane_request::Send {
            pane: pane.to_string(),
            text: send.text.clone(),
            keys: send.keys.clone(),
            enter: send.enter,
            when_idle: false,
            check_canonical: !send.force && unguarded.is_none(),
        }));
    let answer = answered(stream, socket, service)?;
    match answer.outcome() {
        daemon_proto::Outcome::Done => Ok(Typed::Taken),
        daemon_proto::Outcome::Queued => Ok(Typed::Queued(answer.reason)),
        daemon_proto::Outcome::NotThere => {
            Err(Trouble::Refused(not_held_said(socket, pane, "sent")))
        }
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

/// Types the send on an input connection, for a daemon older than the answered send: it answers
/// nothing, so a send that daemon could not queue is lost without a word.
fn type_send_unanswered(
    socket: &Path,
    pane: &str,
    send: &zeno_proto::SendToPane,
) -> Result<(), Trouble> {
    let (mut stream, welcome) = daemon::connect_welcomed(socket, ConnectionKind::Input)?;
    if let Some((what, since)) = daemon_proto::version::send_needs(!send.keys.is_empty())
        && let Some(refused) = daemon_proto::version::too_old(
            daemon::OURS,
            welcome.protocol.as_ref(),
            since,
            what,
            "sent",
        )
    {
        return Err(Trouble::Refused(refused));
    }
    let event = daemon_proto::InputEvent {
        pane: pane.to_string(),
        sent_at_ns: None,
        input: Some(daemon_proto::input_event::Input::Send(daemon_proto::input_event::Send {
            text: send.text.clone(),
            enter: send.enter,
            keys: send.keys.clone(),
        })),
    };
    daemon::send(&mut stream, socket, &event).map_err(|trouble| match trouble {
        Trouble::Unreachable(why) => {
            Trouble::Unreachable(format!("nothing was sent to {pane}: {why}"))
        }
        other => other,
    })
}

/// Asks the daemon to compact the agent in a pane, and then to give it `then`, as the window asks
/// it, saying what it waits for when the agent is not at its prompt.
fn compact_pane(
    socket: &Path,
    pane: &str,
    compact: &zeno_proto::CompactPane,
) -> Result<Response, Trouble> {
    let said = |text: &str| Some(text.trim().to_string()).filter(|text| !text.is_empty());
    let (focus, then) = (said(&compact.focus), said(&compact.then));
    let (since, what) = match (&compact.guards, then.is_some()) {
        (Some(_), _) => (daemon_proto::version::PLUGINS, "guard a compaction"),
        (None, true) => (daemon_proto::version::COMPACT_THEN, "follow a compaction with a prompt"),
        (None, false) => (0, "compact an agent"),
    };
    let guards = compact.guards.as_ref().map(guards);
    let service = pane_service(daemon_proto::pane_request::Request::Compact(
        daemon_proto::pane_request::Compact { pane: pane.to_string(), focus, then, guards },
    ));
    let answer = asked_of_one_since(socket, service, since, what)?;
    if let Some(guards) = compact.guards.as_ref().filter(|guards| guards.cancel) {
        return Ok(cancelled(answer, guards.operation.as_deref()));
    }
    queued_at_prompt(socket, pane, answer, "compacted")
}

/// Asks the daemon to clear the context of the agent in a pane, and then to give it `then`.
fn clear_pane(
    socket: &Path,
    pane: &str,
    clear: &zeno_proto::ClearAgent,
) -> Result<Response, Trouble> {
    let then = Some(clear.then.trim().to_string()).filter(|then| !then.is_empty());
    let (since, what) = match &clear.guards {
        Some(_) => (daemon_proto::version::PLUGINS, "guard a clear"),
        None => (daemon_proto::version::CLEARS, "clear an agent"),
    };
    let guards = clear.guards.as_ref().map(guards);
    let service = pane_service(daemon_proto::pane_request::Request::Clear(
        daemon_proto::pane_request::Clear { pane: pane.to_string(), then, guards },
    ));
    let answer = asked_of_one_since(socket, service, since, what)?;
    if let Some(guards) = clear.guards.as_ref().filter(|guards| guards.cancel) {
        return Ok(cancelled(answer, guards.operation.as_deref()));
    }
    queued_at_prompt(socket, pane, answer, "cleared")
}

/// What taking back a queued compaction or clear answers: it waits on nothing, and says so when
/// no matching work was queued.
fn cancelled(answer: daemon_proto::Answer, operation: Option<&str>) -> Response {
    match answer.outcome() {
        daemon_proto::Outcome::AlreadySo if answer.reason == daemon_proto::CANCEL_ALREADY_TYPED => {
            Response::noted(zeno_core::intent::CANCEL_TOO_LATE)
        }
        daemon_proto::Outcome::AlreadySo => {
            Response::noted(zeno_core::intent::nothing_to_cancel(operation))
        }
        _ => changed(answer),
    }
}

/// The daemon's form of a compaction's guards, which the window's schema spells the same way.
fn guards(guards: &zeno_proto::CompactionGuards) -> daemon_proto::pane_request::Guards {
    daemon_proto::pane_request::Guards {
        expect_session: guards.expect_session.clone(),
        expect_no_session: guards.expect_no_session,
        expect_context: guards.expect_context,
        unless_pending: guards.unless_pending,
        operation: guards.operation.clone(),
        cancel: guards.cancel,
    }
}

/// What a line queued for an agent's prompt answers: what it waits for when the agent is not at
/// its prompt.
fn queued_at_prompt(
    socket: &Path,
    pane: &str,
    answer: daemon_proto::Answer,
    done: &str,
) -> Result<Response, Trouble> {
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, done),
        daemon_proto::Outcome::Done => {
            let held = snapshot(socket)?;
            let record = held.panes.iter().find(|record| record.pane == pane);
            let note = record.and_then(|record| {
                let subagents = record.facts.as_ref().map_or(0, |facts| facts.subagents);
                word_for(record.shown_state()).queued_note(subagents)
            });
            note.map_or_else(|| changed(answer), Response::noted)
        }
        _ => changed(answer),
    })
}

/// Marks a pane unread on its daemon. With no window, nobody has seen it either, so that is all.
fn mark_unread(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let service = pane_service(daemon_proto::pane_request::Request::Unseen(
        daemon_proto::pane_request::Unseen { pane: pane.to_string() },
    ));
    let since = daemon_proto::version::MARKS_UNREAD;
    let answer = asked_of_one_since(socket, service, since, "mark a pane unread")?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "marked unread"),
        _ => changed(answer),
    })
}

/// Marks a pane's finish seen on its daemon, as a window that showed it would.
fn mark_seen(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let service =
        pane_service(daemon_proto::pane_request::Request::Seen(daemon_proto::pane_request::Seen {
            panes: vec![pane.to_string()],
        }));
    let answer = asked(socket, service)?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "marked seen"),
        _ => changed(answer),
    })
}

/// Restarts a pane's agent, and says what its daemon typed, as a window's answer does.
fn restart_agent(
    socket: &Path,
    pane: &str,
    restart: &zeno_proto::RestartAgent,
) -> Result<Response, Trouble> {
    let answer = asked_of_one_since(
        socket,
        pane_service(daemon_proto::pane_request::Request::Restart(
            daemon_proto::pane_request::Restart {
                pane: pane.to_string(),
                env: restart.env.clone().into_iter().collect(),
                refuse_with_draft: restart.refuse_with_draft,
            },
        )),
        daemon_proto::version::RESTARTS,
        "restart an agent",
    )?;
    Ok(match (answer.outcome(), answer.detail) {
        (daemon_proto::Outcome::NotThere, _) => not_held(socket, pane, "restarted"),
        (daemon_proto::Outcome::Done, Some(daemon_proto::answer::Detail::Restarted(restarted))) => {
            Response {
                payload: Some(response::Payload::Restarted(zeno_proto::Restarted {
                    pane_id: pane.to_string(),
                    program: restarted.program,
                    killed: restarted.killed,
                    typed: restarted.typed,
                    prompt_has_draft: restarted.prompt_has_draft,
                })),
            }
        }
        (daemon_proto::Outcome::Done, _) => ok(),
        _ => failure(answer.reason),
    })
}

/// Reopens a closed pane this machine's daemon remembers, by its id or callsign, or the one closed
/// most recently, as a window's reopen does: passing over a helper the daemon closed with its
/// parent while anything else is remembered.
fn reopen_pane(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let pane = if pane.is_empty() {
        let closed = snapshot(socket)?.closed;
        let asked_closed = closed.iter().find(|closed| !closed.closed_with_parent);
        let Some(newest) = asked_closed.or(closed.first()).cloned() else {
            return Ok(failure(
                "no pane closed on this machine can be reopened, so nothing was: none closed \
                 recently enough, or each was reopened already. `reopen_closed_minutes` in the \
                 config says how long a closed pane can be reopened."
                    .to_string(),
            ));
        };
        newest.pane
    } else {
        pane.to_string()
    };
    let answer = asked_of_one_since(
        socket,
        pane_service(daemon_proto::pane_request::Request::Reopen(
            daemon_proto::pane_request::Reopen {
                pane,
                tab: Minter::new(Mint::Drawn).tab().to_string(),
            },
        )),
        daemon_proto::version::REOPENS_PANES,
        "reopen a closed pane",
    )?;
    Ok(match (answer.outcome(), answer.detail) {
        (daemon_proto::Outcome::Done, Some(daemon_proto::answer::Detail::Reopened(reopened))) => {
            Response {
                payload: Some(response::Payload::Reopened(zeno_proto::Reopened {
                    pane_id: reopened.pane,
                    daemon_id: String::new(),
                    callsign: reopened.callsign,
                    resumed: reopened.resumed,
                    callsign_taken: reopened.callsign_taken.unwrap_or_default(),
                    name_taken: reopened.name_taken.unwrap_or_default(),
                })),
            }
        }
        _ => failure(answer.reason),
    })
}

/// What `pane` answers to, or answered to while the daemon can still reopen it.
fn callsign_in<'a>(snapshot: &'a daemon_proto::Snapshot, pane: &str) -> Option<&'a str> {
    let open = snapshot.panes.iter().find(|open| open.pane == pane);
    let closed = || snapshot.closed.iter().find(|closed| closed.pane == pane);
    open.and_then(|open| open.callsign.as_deref())
        .or_else(|| closed().map(|closed| closed.callsign.as_str()))
        .filter(|callsign| !callsign.is_empty())
}

/// The closed panes this machine's daemon can still reopen, newest first.
fn closed_panes(snapshot: &daemon_proto::Snapshot) -> Response {
    let panes = snapshot
        .closed
        .iter()
        .map(|closed| zeno_proto::ClosedPane {
            closed_with_parent: closed.closed_with_parent,
            parent_callsign: closed
                .parent
                .as_deref()
                .and_then(|parent| callsign_in(snapshot, parent))
                .unwrap_or_default()
                .to_string(),
            pane_id: closed.pane.clone(),
            daemon_id: String::new(),
            callsign: closed.callsign.clone(),
            label: closed.name.clone().unwrap_or_default(),
            cwd: closed.directory.clone(),
            agent: closed.harness.clone().unwrap_or_default(),
            resumes: closed.resumes,
            closed_at_ms: closed.closed_at_ms,
            until_ms: closed.until_ms,
            home: snapshot.home.clone().unwrap_or_default(),
            conversation_group: closed
                .conversation
                .as_ref()
                .map(|group| group.group.clone())
                .unwrap_or_default(),
        })
        .collect();
    Response { payload: Some(response::Payload::ClosedPanes(zeno_proto::ClosedPanes { panes })) }
}

/// Moves a pane into a new hidden tab of its own, as a window's hide does. A hidden pane is left
/// where it is.
fn hide_pane(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let held = snapshot(socket)?;
    let Some(tab) = tab_holding(&held, pane) else {
        return Ok(not_held(socket, pane, "hidden"));
    };
    if tab.hidden {
        return Ok(ok());
    }
    let tab = Minter::new(Mint::Drawn).tab().to_string();
    let placement = daemon_proto::Placement {
        r#where: Some(daemon_proto::placement::Where::NewTab(daemon_proto::placement::NewTab {
            floating: None,
            tab,
            label: Some(daemon_proto::Label::default()),
            hidden: true,
        })),
    };
    let answer = asked_of_one_that_hides(
        socket,
        pane_service(daemon_proto::pane_request::Request::Move(daemon_proto::pane_request::Move {
            pane: pane.to_string(),
            placement: Some(placement),
        })),
        "hide a pane",
    )?;
    Ok(changed(answer))
}

/// Shows the hidden tab holding a pane, whole, as a window's show does
/// (`zeno_seam::session::show_pane` says why the tab rather than the pane). A pane that is not
/// hidden is left where it is.
fn show_pane(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let held = snapshot(socket)?;
    let Some(tab) = tab_holding(&held, pane) else {
        return Ok(not_held(socket, pane, "shown"));
    };
    if !tab.hidden {
        return Ok(ok());
    }
    let parent =
        held.panes.iter().find(|held| held.pane == pane).and_then(|held| held.parent.as_deref());
    let label = parent.and_then(|parent| helpers_label(&held, parent, tab));
    let answer = asked_of_one_since(
        socket,
        daemon_proto::request::Service::Tab(daemon_proto::TabRequest {
            request: Some(daemon_proto::tab_request::Request::SetHidden(
                daemon_proto::tab_request::SetHidden { tab: tab.tab.clone(), hidden: false, label },
            )),
        }),
        daemon_proto::version::HELPERS,
        "show a hidden tab whole",
    )?;
    Ok(changed(answer))
}

fn tab_holding<'a>(held: &'a daemon_proto::Snapshot, pane: &str) -> Option<&'a daemon_proto::Tab> {
    held.tabs.iter().find(|tab| local_members(tab).iter().any(|held| held == pane))
}

/// The name a parent's helpers' tab comes forward with: the parent's as it is called now, unless
/// a person renamed the tab or it already has that name.
fn helpers_label(
    held: &daemon_proto::Snapshot,
    parent: &str,
    tab: &daemon_proto::Tab,
) -> Option<daemon_proto::Label> {
    let parent_name = held
        .panes
        .iter()
        .find(|held| held.pane == parent)
        .and_then(daemon_proto::Pane::name_or_callsign)?;
    making::restored_helpers_label(parent_name, tab.label.as_ref())
}

/// Shows a parent's hidden helpers together, or with `hidden` hides them again: a window's Show
/// Helpers and Hide Helpers, against the daemon's own tabs (`zeno_seam::session::show_helpers`
/// says why whole tabs, and which).
fn helpers_hidden(socket: &Path, parent: &str, hidden: bool) -> Result<Response, Trouble> {
    let held = snapshot(socket)?;
    let helper = |pane: &str| {
        held.panes.iter().any(|held| held.pane == pane && held.parent.as_deref() == Some(parent))
    };
    let mut any = false;
    let mut tabs = Vec::new();
    for tab in &held.tabs {
        let panes = local_members(tab);
        if !panes.iter().any(|pane| helper(pane)) {
            continue;
        }
        any = true;
        let wanted = if hidden { panes.iter().all(|pane| helper(pane)) } else { true };
        if tab.hidden != hidden && wanted {
            tabs.push(tab);
        }
    }
    if !any {
        return Ok(failure(format!(
            "this machine's daemon holds no helper of {parent}, so nothing was {}. `zeno window` \
             lists each helper under the pane that made it.",
            if hidden { "hidden" } else { "shown" }
        )));
    }
    for tab in tabs {
        let label = if hidden { None } else { helpers_label(&held, parent, tab) };
        let answer = asked_of_one_since(
            socket,
            daemon_proto::request::Service::Tab(daemon_proto::TabRequest {
                request: Some(daemon_proto::tab_request::Request::SetHidden(
                    daemon_proto::tab_request::SetHidden { tab: tab.tab.clone(), hidden, label },
                )),
            }),
            daemon_proto::version::HELPERS,
            if hidden { "hide a pane's helpers" } else { "show a pane's helpers" },
        )?;
        if !matches!(
            answer.outcome(),
            daemon_proto::Outcome::Done | daemon_proto::Outcome::AlreadySo
        ) {
            return Ok(changed(answer));
        }
    }
    Ok(ok())
}

/// Hands this machine's helpers to another pane it holds open, as a window's adopt does
/// (`zeno_seam::session::adopt_helpers`): one helper, or every helper of a pane that this
/// daemon holds. Not to a pane on another machine, which only a window can say is open: the
/// daemon takes any parent it does not hold, and a misspelled name would be written down as one.
///
/// What can be checked for every helper is checked before the daemon is asked about any, so that
/// a refusal hands over nothing; the daemon checks each again as it is asked. A parent that is
/// itself one of the helpers `--helpers-of` names takes the others, as a window's adopt does.
fn adopt_helpers(socket: &Path, adopt: &zeno_proto::AdoptHelpers) -> Result<Response, Trouble> {
    let parent = named(&adopt.parent, "handed over")?;
    let held = snapshot(socket)?;
    let helpers: Vec<&daemon_proto::Pane> = if adopt.helpers_of.is_empty() {
        let pane = named(&adopt.pane_id, "handed over")?;
        match held.panes.iter().find(|held| held.pane == pane) {
            Some(helper) => vec![helper],
            None => return Ok(not_held(socket, pane, "handed over")),
        }
    } else {
        let old = Some(adopt.helpers_of.as_str());
        let others =
            |held: &&daemon_proto::Pane| held.parent.as_deref() == old && held.pane != parent;
        held.panes.iter().filter(others).collect()
    };
    if helpers.is_empty() {
        return Ok(failure(format!(
            "this machine's daemon holds no helper of {} other than {parent}, so nothing was \
             handed over. `zeno window` lists each helper under its parent.",
            adopt.helpers_of
        )));
    }
    let called =
        |pane: &daemon_proto::Pane| pane.name_or_callsign().unwrap_or(&pane.pane).to_string();
    let Some(parent_held) = held.panes.iter().find(|held| held.pane == parent) else {
        return Ok(not_held(socket, parent, "handed over"));
    };
    let parent_called = called(parent_held);
    let mut at = Some(parent_held);
    for _ in 0..held.panes.len() {
        let Some(pane) = at else { break };
        if let Some(helper) = helpers.iter().find(|helper| helper.pane == pane.pane) {
            let helper = called(helper);
            return Ok(failure(if pane.pane == parent {
                format!("{helper} cannot be its own helper, so nothing was handed over.")
            } else {
                format!(
                    "{parent_called} is a helper of {helper}, so {helper} cannot be its helper, \
                     and nothing was handed over."
                )
            }));
        }
        at = pane.parent.as_deref().and_then(|up| held.panes.iter().find(|held| held.pane == up));
    }
    let label = daemon_proto::Label {
        text: Some(zeno_core::making::helpers_tab(&parent_called)),
        generation: zeno_core::making::HELPERS_TAB_GENERATION,
    };
    let mut adopted = Vec::new();
    let mut already = Vec::new();
    for helper in helpers {
        let answer = asked_of_one_since(
            socket,
            pane_service(daemon_proto::pane_request::Request::Adopt(
                daemon_proto::pane_request::Adopt {
                    pane: helper.pane.clone(),
                    parent: parent.to_string(),
                    tab: Minter::new(Mint::Drawn).tab().to_string(),
                    label: Some(label.clone()),
                },
            )),
            daemon_proto::version::ADOPTION,
            "change a helper's parent",
        )?;
        match answer.outcome() {
            daemon_proto::Outcome::Done => adopted.push(called(helper)),
            daemon_proto::Outcome::AlreadySo => already.push(called(helper)),
            _ if adopted.is_empty() => return Ok(failure(answer.reason)),
            _ => {
                return Ok(failure(format!(
                    "{} became helpers of {parent_called}, and then this machine's daemon did not \
                     hand over {}: {} The rest were not handed over.",
                    adopted.join(", "),
                    called(helper),
                    answer.reason
                )));
            }
        }
    }
    Ok(Response {
        payload: Some(response::Payload::Adopted(zeno_proto::Adopted {
            helpers: adopted,
            parent: parent_called,
            already,
        })),
    })
}

/// Says which compaction thresholds apply to a pane, as the window's `pane compaction` does.
fn pane_compaction(socket: &Path, pane: &str) -> Result<Response, Trouble> {
    let Some(held) = snapshot(socket)?.panes.into_iter().find(|held| held.pane == pane) else {
        return Ok(not_held(socket, pane, "read"));
    };
    let thresholds = pane_thresholds(&held).unwrap_or_default();
    Ok(Response { payload: Some(response::Payload::PaneThresholds(thresholds)) })
}

/// Sets or removes settings a plugin has for one pane alone, as the window's `plugin set` does.
fn set_pane_plugin_settings(
    socket: &Path,
    pane: &str,
    set: &zeno_proto::SetPanePluginSettings,
) -> Result<Response, Trouble> {
    let answer = asked_of_one_since(
        socket,
        pane_service(daemon_proto::pane_request::Request::SetPluginSettings(
            daemon_proto::pane_request::SetPluginSettings {
                pane: pane.to_string(),
                plugin: set.plugin.clone(),
                set_json: set.set_json.clone(),
                unset: set.unset.clone(),
            },
        )),
        daemon_proto::version::PLUGINS,
        "set a plugin's settings for one pane",
    )?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "changed"),
        _ => changed(answer),
    })
}

/// The compaction thresholds a daemon says apply to a pane, or none from one that says none.
fn pane_thresholds(pane: &daemon_proto::Pane) -> Option<zeno_proto::PaneThresholds> {
    let (effective, withheld) = daemon_proto::compaction::read_applied(pane.compaction.as_ref())?;
    let source = |source: &zeno_core::compaction::Source| zeno_proto::PaneThreshold {
        source: source.as_str().to_string(),
        from: source.from().unwrap_or_default().to_string(),
        ..zeno_proto::PaneThreshold::default()
    };
    let percent = |resolved: &zeno_core::compaction::Resolved| zeno_proto::PaneThreshold {
        percent: resolved.value.map(u32::from),
        ..source(&resolved.source)
    };
    let tokens = |resolved: &zeno_core::compaction::Resolved<u64>| zeno_proto::PaneThreshold {
        tokens: resolved.value,
        ..source(&resolved.source)
    };
    Some(zeno_proto::PaneThresholds {
        compact_at: Some(percent(&effective.compact_at)),
        compact_nudge_at: Some(percent(&effective.nudge_at)),
        compact_at_tokens: Some(tokens(&effective.compact_at_tokens)),
        compact_nudge_at_tokens: Some(tokens(&effective.nudge_at_tokens)),
        nudge_withheld: withheld
            .map(zeno_core::compaction::Withheld::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// Makes a pane quiet or lets it notify again: `quiet`, or the other of what it is now.
fn quiet_pane(socket: &Path, pane: &str, quiet: Option<bool>) -> Result<Response, Trouble> {
    let quiet = match quiet {
        Some(quiet) => quiet,
        None => !snapshot(socket)?.panes.iter().any(|held| held.pane == pane && held.quiet),
    };
    let answer = asked_of_one_that_hides(
        socket,
        pane_service(daemon_proto::pane_request::Request::Quiet(
            daemon_proto::pane_request::Quiet { pane: pane.to_string(), quiet },
        )),
        "make a pane quiet",
    )?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "changed"),
        _ => changed(answer),
    })
}

/// Calls a pane something, or with a blank name takes its name away, as a window's rename does.
fn rename_pane(socket: &Path, pane: &str, name: &str) -> Result<Response, Trouble> {
    let label = Some(name.trim().to_string()).filter(|name| !name.is_empty());
    let answer = asked(
        socket,
        pane_service(daemon_proto::pane_request::Request::Rename(
            daemon_proto::pane_request::Rename { pane: pane.to_string(), name: label },
        )),
    )?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "renamed"),
        _ => changed(answer),
    })
}

fn set_pane_color(socket: &Path, pane: &str, color: &str) -> Result<Response, Trouble> {
    let color = zeno_core::color::parse_color_request(color)
        .map_err(|why| Trouble::Refused(why.to_string()))?;
    let answer = asked_of_one_since(
        socket,
        pane_service(daemon_proto::pane_request::Request::SetColor(
            daemon_proto::pane_request::SetColor { pane: pane.to_string(), color },
        )),
        daemon_proto::version::PERSON_COLORS,
        "set pane color",
    )?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "colored"),
        _ => changed(answer),
    })
}

/// Closes `pane`, as the agent in `by` when the request came from a pane.
fn close_pane(socket: &Path, pane: &str, by: &str, after_turn: bool) -> Result<Response, Trouble> {
    let request = pane_service(daemon_proto::pane_request::Request::Close(
        daemon_proto::pane_request::Close {
            pane: pane.to_string(),
            by: by.to_string(),
            after_turn,
            ..Default::default()
        },
    ));
    let answer = if after_turn {
        asked_of_one_since(
            socket,
            request,
            daemon_proto::version::CLOSE_AFTER_TURN,
            "close a pane after its turn",
        )?
    } else {
        asked(socket, request)?
    };
    Ok(match answer.outcome() {
        daemon_proto::Outcome::NotThere => not_held(socket, pane, "closed"),
        _ => changed(answer),
    })
}

/// Makes a pane as a window's `pane new` does, by the rules that need nothing but this daemon:
/// beside the pane named, or with `--hidden` in a hidden tab of its own that starts where that
/// pane is, or for a hidden helper in the tab its parent's helpers share. With no pane named there
/// is no keyboard's pane to split, so it gets a tab of its own, as a window showing nothing gives
/// one; a tab no window holds joins the next that opens. The keyboard `--focus` asks for is a
/// window's, so with none it asks nothing.
///
/// The pane is told the caller's `$ZENO_SOCKET`, as a window tells the panes it makes its own,
/// so that it drives the window once one is back.
fn make_pane(
    socket: &Path,
    split: &zeno_proto::SplitPane,
    environment: &BTreeMap<String, String>,
) -> Result<Response, Trouble> {
    let Some(side) = split_side(&split.side) else {
        return Ok(failure(format!(
            "there is no side called {:?}, so nothing was made. They are left, right, up \
             and down, and the CLI only sends those, so this is a bug in zeno.",
            split.side
        )));
    };
    if split.hidden && split.take_focus {
        return Ok(failure(zeno_core::making::HIDDEN_AND_FOCUSED.to_string()));
    }
    if let Some(why) = opens_elsewhere(socket, split)? {
        return Ok(failure(why));
    }
    let beside = said(&split.pane_id);
    let new = pane_asked(split, side, environment);
    let mut held: Option<daemon_proto::Snapshot> = None;
    let lookup = |pane: &str| {
        if held.is_none() {
            held = Some(snapshot(socket)?);
        }
        Ok(held.iter().flat_map(|held| &held.panes).find(|held| held.pane == pane).map(|held| {
            making::Held {
                name: held.name_or_callsign().unwrap_or(pane).to_string(),
                cwd: held.directory.clone(),
            }
        }))
    };
    let mut drawn = Minter::new(Mint::Drawn);
    let minted = making::Minted { pane: drawn.pane().to_string(), tab: drawn.tab().to_string() };
    let made = minted.pane.clone();
    let tab = minted.tab.clone();
    let mut create = match making::create(new, lookup, minted) {
        Ok(create) => create,
        Err(making::Unmade::NotHeld(pane)) => return Ok(not_held(socket, &pane, "made")),
        Err(making::Unmade::Lookup(trouble)) => return Err(trouble),
    };
    if split.new_tab {
        create.placement = Some(daemon_proto::Placement {
            r#where: Some(making::new_tab(tab.clone(), split.hidden)),
        });
    } else if split.floating.is_some() {
        let over = beside.as_deref();
        let bounds = match over {
            Some(pane) => float_place(Some(&snapshot(socket)?), pane),
            None => float_place(None, ""),
        };
        create.placement = Some(daemon_proto::Placement {
            r#where: Some(daemon_proto::floating::floating_placement(&tab, over, bounds)),
        });
    }
    let create = pane_service(daemon_proto::pane_request::Request::Create(create));
    let answer = match (split.hidden, split.quiet) {
        // The newest of these, so a daemon that knows types knows every other field too.
        _ if !split.r#type.is_empty() => asked_of_one_since(
            socket,
            create,
            daemon_proto::version::PANE_TYPES,
            "make a pane of a type",
        ),
        _ if split.show_in_sidebar == Some(false) => asked_of_one_since(
            socket,
            create,
            daemon_proto::version::PANE_SIDEBAR,
            "exclude a pane from the sidebar",
        ),
        // The newest of these, so a daemon that holds a prompt knows every other field too.
        _ if !split.prompt.is_empty() => asked_of_one_since(
            socket,
            create,
            daemon_proto::version::FIRST_PROMPTS,
            "hold a first prompt for a new pane's agent",
        ),
        _ if split.floating.is_some() => asked_of_one_since(
            socket,
            create,
            daemon_proto::version::FLOATING_PANES,
            "make a floating pane",
        ),
        _ if !split.parent.is_empty() => {
            asked_of_one_since(socket, create, daemon_proto::version::HELPERS, "make a helper")
        }
        (true, _) => asked_of_one_that_hides(socket, create, "make a hidden pane"),
        (false, true) => asked_of_one_that_hides(socket, create, "make a quiet pane"),
        (false, false) => asked(socket, create),
    };
    // The id was minted here and sent with the request, so a daemon that took it and hung up
    // may have made exactly that pane: say which, as the window does, rather than invite a retry.
    let answer = answer.map_err(|trouble| uncertain_create(&made, trouble))?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::Done => made_pane(made, answer.detail),
        daemon_proto::Outcome::NotThere => {
            not_held(socket, beside.as_deref().unwrap_or_default(), "made")
        }
        _ => failure(answer.reason),
    })
}

/// Why a pane whose type opens on another machine is not made: with no window, one is made only on
/// this machine.
fn opens_elsewhere(
    socket: &Path,
    split: &zeno_proto::SplitPane,
) -> Result<Option<String>, Trouble> {
    // A helper is made on its parent's machine.
    if split.r#type.is_empty() || !split.parent.is_empty() {
        return Ok(None);
    }
    let opens_on = type_opens_on(socket, &split.r#type, &split.args_json)?;
    Ok(opens_on.and_then(|on| elsewhere(&split.r#type, &on)))
}

/// Where a pane of a type opens when nobody names a machine, if the type or its files say. Refused
/// when the daemon can make none of it.
pub(crate) fn type_opens_on(
    socket: &Path,
    r#type: &str,
    args_json: &str,
) -> Result<Option<daemon_proto::OpensOn>, Trouble> {
    let asked =
        daemon_proto::TypeOpensOn { r#type: r#type.to_string(), args_json: args_json.to_string() };
    let asked = daemon_proto::session_request::Request::TypeOpensOn(asked);
    let answer = asked_of_one_since(
        socket,
        daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(asked),
        }),
        daemon_proto::version::PANE_TYPES,
        "make a pane of a type",
    )?;
    match answer.detail {
        Some(daemon_proto::answer::Detail::OpensOn(on)) => {
            Ok((!on.daemon.is_empty()).then_some(on))
        }
        _ => Err(Trouble::Refused(format!("{}; nothing was made", answer.reason))),
    }
}

fn elsewhere(pane_type: &str, opens_on: &daemon_proto::OpensOn) -> Option<String> {
    (!opens_on.is_this && !opens_on.daemon.is_empty()).then(|| {
        format!(
            "a pane of the type {pane_type} opens on {}, and with no window open a pane is made \
             only on this machine, so nothing was made. Run this on {0}, or open a Zeno window.",
            opens_on.machine
        )
    })
}

fn said(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

fn pane_asked(
    split: &zeno_proto::SplitPane,
    side: daemon_proto::Side,
    environment: &BTreeMap<String, String>,
) -> making::NewPane {
    let window = environment
        .get(environment::WINDOW_SOCKET)
        .filter(|window| !window.is_empty())
        .map(|window| (environment::WINDOW_SOCKET.to_string(), window.clone()));
    making::NewPane {
        beside: said(&split.pane_id),
        side,
        ratio: (split.ratio > 0.0).then_some(split.ratio),
        hidden: split.hidden,
        quiet: split.quiet,
        show_in_sidebar: split.show_in_sidebar,
        cwd: said(&split.cwd),
        run: said(&split.run),
        name: said(&split.name),
        parent: said(&split.parent),
        env: window.into_iter().collect(),
        prompt: said(&split.prompt),
        pane_type: said(&split.r#type),
        args_json: split.args_json.clone(),
    }
}

fn split_side(side: &str) -> Option<daemon_proto::Side> {
    Some(match side {
        "left" => daemon_proto::Side::Left,
        "right" => daemon_proto::Side::Right,
        "up" => daemon_proto::Side::Up,
        "down" => daemon_proto::Side::Down,
        _ => return None,
    })
}

fn uncertain_create(pane: &str, trouble: Trouble) -> Trouble {
    match trouble {
        Trouble::Unanswered(detail) => Trouble::MayHaveMade {
            reason: zeno_core::making::may_have_made(pane, detail.trim_end_matches('.')),
            pane: pane.to_string(),
        },
        trouble => trouble,
    }
}

fn made_pane(pane_id: String, detail: Option<daemon_proto::answer::Detail>) -> Response {
    let callsign = match detail {
        Some(daemon_proto::answer::Detail::Created(created)) => created.callsign,
        _ => String::new(),
    };
    Response {
        payload: Some(response::Payload::Made(zeno_proto::Made {
            pane_id,
            callsign,
            note: String::new(),
        })),
    }
}

pub(crate) fn canvas_needs_window(request: &Request) -> Option<&'static str> {
    use open_canvas::Placement;
    if matches!(request.payload, Some(request::Payload::ScreenshotCanvas(_))) {
        return Some(
            "canvas screenshot needs a window: the window that draws the canvas takes the picture",
        );
    }
    if matches!(request.payload, Some(request::Payload::ScrollCanvas(_))) {
        return Some("canvas scroll needs a window: the window that draws the canvas scrolls it");
    }
    if matches!(request.payload, Some(request::Payload::ScreenshotWindow(_))) {
        return Some("window screenshot needs a window: the window draws the picture itself");
    }
    if matches!(request.payload, Some(request::Payload::SendInput(_))) {
        return Some("input needs a window to click and type in");
    }
    let Some(request::Payload::OpenCanvas(open)) = &request.payload else { return None };
    if is_url(open.document.as_ref()) {
        return Some(URL_CANVAS_NEEDS_WINDOW);
    }
    if open.take_focus {
        return Some("canvas open --focus needs a window to move the keyboard");
    }
    let names_daemon = match &open.placement {
        Some(Placement::Beside(split)) => {
            !split.daemon_id.is_empty() || !split.new_pane_daemon_id.is_empty()
        }
        Some(Placement::NewTab(tab)) => !tab.daemon_id.is_empty(),
        None => return Some("a canvas needs a split or tab placement"),
    };
    names_daemon.then_some("canvas open --daemon needs a window to choose a machine")
}

/// A daemon asked directly reads neither `canvas_policy` nor `open_urls`, which decide whether
/// a page from the web may be shown at all, so only a window takes one.
const URL_CANVAS_NEEDS_WINDOW: &str =
    "a URL canvas needs a window, which holds the settings that decide whether it may load";

fn is_url(document: Option<&zeno_proto::CanvasDocument>) -> bool {
    document.is_some_and(|document| document.kind() == zeno_proto::CanvasKind::Url)
}

fn caller<'a>(request: &'a Request, environment: &'a BTreeMap<String, String>) -> &'a str {
    if request.from_pane.is_empty() {
        environment.get(environment::PANE_NAME).map_or("", String::as_str)
    } else {
        &request.from_pane
    }
}

fn open_canvas(
    socket: &Path,
    open: &zeno_proto::OpenCanvas,
    from: &str,
    held: Option<&daemon_proto::Snapshot>,
) -> Result<Response, Trouble> {
    use open_canvas::Placement;
    let mut drawn = Minter::new(Mint::Drawn);
    let made = drawn.pane().to_string();
    let minted_tab = drawn.tab().to_string();
    let new_tab = || making::new_tab(minted_tab.clone(), open.hidden);
    let (placement, source) = if open.hidden {
        let source = match open.placement.as_ref() {
            Some(Placement::Beside(split)) => split.pane_id.as_str(),
            Some(Placement::NewTab(tab)) => tab.pane_id.as_str(),
            None => "",
        };
        (new_tab(), source)
    } else if open.floating.is_some() {
        let anchor = match open.placement.as_ref() {
            Some(Placement::Beside(split)) if !split.pane_id.is_empty() => {
                Some(split.pane_id.as_str())
            }
            Some(Placement::NewTab(tab)) if !tab.pane_id.is_empty() => Some(tab.pane_id.as_str()),
            _ => None,
        };
        let bounds = match anchor {
            Some(pane) => float_place(Some(&snapshot(socket)?), pane),
            None => float_place(None, ""),
        };
        let placed = daemon_proto::floating::floating_placement(&minted_tab, anchor, bounds);
        (placed, anchor.unwrap_or(""))
    } else {
        match open.placement.as_ref() {
            Some(Placement::Beside(split)) if !split.pane_id.is_empty() => {
                let side = split_side(&split.side).ok_or_else(|| {
                    Trouble::Refused(format!("unknown canvas split side {:?}", split.side))
                })?;
                let ratio = (split.ratio > 0.0).then_some(split.ratio);
                (making::beside(split.pane_id.clone(), side, ratio), split.pane_id.as_str())
            }
            Some(Placement::NewTab(tab)) => {
                if !tab.pane_id.is_empty()
                    && !held
                        .is_some_and(|held| held.panes.iter().any(|pane| pane.pane == tab.pane_id))
                {
                    return Ok(not_held(socket, &tab.pane_id, "made"));
                }
                (new_tab(), tab.pane_id.as_str())
            }
            _ => (new_tab(), ""),
        }
    };
    let document = canvas_document(open.document.clone())?;
    let create = daemon_proto::pane_request::CreateCanvas {
        pane: made.clone(),
        placement: Some(daemon_proto::Placement { r#where: Some(placement) }),
        name: (!open.name.trim().is_empty()).then(|| open.name.trim().to_string()),
        document: Some(document),
        quiet: false,
        show_in_sidebar: open.show_in_sidebar,
        opened_by: (!from.is_empty()).then(|| from.to_string()),
        callsigns_elsewhere: Vec::new(),
    };
    let request = daemon_proto::pane_request::Request::CreateCanvas(create);
    let answer = if open.show_in_sidebar == Some(false) {
        asked_of_one_since(
            socket,
            pane_service(request),
            daemon_proto::version::PANE_SIDEBAR,
            "exclude a canvas from the sidebar",
        )
    } else {
        ask_canvas(socket, request, "open a canvas")
    }
    .map_err(|trouble| uncertain_create(&made, trouble))?;
    Ok(match answer.outcome() {
        daemon_proto::Outcome::Done => made_pane(made, answer.detail),
        daemon_proto::Outcome::NotThere => not_held(socket, source, "made"),
        _ => failure(answer.reason),
    })
}

fn canvas_pane(socket: &Path, named: &str, from: &str) -> Result<String, Trouble> {
    if !named.is_empty() {
        return Ok(named.to_string());
    }
    canvas::opened_by(
        from,
        snapshot(socket)?.panes.into_iter().filter_map(|pane| {
            let Some(daemon_proto::pane::Kind::Canvas(canvas)) = pane.kind else { return None };
            let name =
                pane.callsign.filter(|name| !name.is_empty()).unwrap_or_else(|| pane.pane.clone());
            Some((pane.pane, name, canvas.opened_by))
        }),
    )
    .map_err(Trouble::Refused)
}

fn canvas_document(
    document: Option<zeno_proto::CanvasDocument>,
) -> Result<daemon_proto::CanvasDocument, Trouble> {
    let document = document.ok_or_else(|| Trouble::Refused("a canvas needs a document".into()))?;
    if !document.machine.is_empty() {
        return Err(Trouble::Refused(
            "--machine needs a Zeno window, which is what knows the other machines".into(),
        ));
    }
    let kind = match document.kind() {
        zeno_proto::CanvasKind::Unspecified => CanvasKind::Unknown,
        zeno_proto::CanvasKind::Markdown => CanvasKind::Markdown,
        zeno_proto::CanvasKind::Html => CanvasKind::Html,
        zeno_proto::CanvasKind::Image => CanvasKind::Image,
        zeno_proto::CanvasKind::Url => CanvasKind::Url,
    };
    let (body, title) = (document.body, document.title);
    CanvasDocument::from_parts(kind, body, title, &document.image_type, String::new())
        .map(daemon_proto::canvas::encode)
        .map_err(Trouble::Refused)
}

fn ask_canvas(
    socket: &Path,
    request: daemon_proto::pane_request::Request,
    what: &str,
) -> Result<daemon_proto::Answer, Trouble> {
    asked_of_one_since(socket, pane_service(request), daemon_proto::version::CANVASES, what)
}

fn write_canvas(
    socket: &Path,
    pane: String,
    document: Option<zeno_proto::CanvasDocument>,
) -> Result<Response, Trouble> {
    use daemon_proto::{answer::Detail, pane_request};
    let write = pane_request::WriteCanvas { pane, document: Some(canvas_document(document)?) };
    let answer = ask_canvas(socket, pane_request::Request::WriteCanvas(write), "write a canvas")?;
    if matches!(&answer.detail, Some(Detail::CanvasWritten(written)) if written.durability_unknown)
    {
        return Err(Trouble::Unanswered(answer.reason));
    }
    if answer.outcome() != daemon_proto::Outcome::Done {
        return Ok(failure(answer.reason));
    }
    let Some(Detail::CanvasWritten(written)) = answer.detail else {
        return Err(Trouble::Unanswered(
            "the daemon acknowledged the canvas write without a revision".into(),
        ));
    };
    Ok(Response {
        payload: Some(response::Payload::CanvasWritten(zeno_proto::CanvasWritten {
            revision: written.revision,
            // A window knows `canvas_policy`; a daemon asked directly does not.
            note: String::new(),
        })),
    })
}

fn roster_canvas_kind(kind: daemon_proto::CanvasKind) -> i32 {
    match kind {
        daemon_proto::CanvasKind::Markdown => zeno_proto::CanvasKind::Markdown.into(),
        daemon_proto::CanvasKind::Html => zeno_proto::CanvasKind::Html.into(),
        daemon_proto::CanvasKind::Image => zeno_proto::CanvasKind::Image.into(),
        daemon_proto::CanvasKind::Url => zeno_proto::CanvasKind::Url.into(),
        daemon_proto::CanvasKind::Unspecified => zeno_proto::CanvasKind::Unspecified.into(),
    }
}

/// The daemon's report as the window would have answered with it. The daemon has already cut
/// it to what is kept of a page's.
fn roster_script_errors(
    reported: daemon_proto::CanvasScriptErrors,
) -> zeno_proto::CanvasScriptErrors {
    use daemon_proto::canvas_script_error::Kind as Daemon;
    use zeno_proto::canvas_script_error::Kind;
    zeno_proto::CanvasScriptErrors {
        errors: reported
            .errors
            .into_iter()
            .map(|error| zeno_proto::CanvasScriptError {
                kind: match error.kind() {
                    Daemon::Parse => Kind::Parse,
                    Daemon::Exception => Kind::Exception,
                    Daemon::Rejection => Kind::Rejection,
                    Daemon::Load => Kind::Load,
                    Daemon::Unspecified => Kind::Unspecified,
                }
                .into(),
                message: error.message,
                line: error.line,
                column: error.column,
                source: error.source,
            })
            .collect(),
        truncated: reported.truncated,
    }
}

fn read_canvas(socket: &Path, pane: String) -> Result<Response, Trouble> {
    use daemon_proto::{answer::Detail, pane_request};
    let read = pane_request::ReadCanvas { pane };
    let answer = ask_canvas(socket, pane_request::Request::ReadCanvas(read), "read a canvas")?;
    if answer.outcome() != daemon_proto::Outcome::Done {
        return Ok(failure(answer.reason));
    }
    let Some(Detail::CanvasRead(read)) = answer.detail else {
        return Err(Trouble::Refused("the daemon did not return a canvas document".into()));
    };
    let document = read
        .document
        .ok_or_else(|| Trouble::Refused("the daemon returned an empty canvas answer".into()))?;
    if document.kind() == daemon_proto::CanvasKind::Unspecified {
        return Err(Trouble::Refused("the daemon returned an unknown canvas kind".into()));
    }
    let kind = roster_canvas_kind(document.kind());
    Ok(Response {
        payload: Some(response::Payload::CanvasRead(zeno_proto::CanvasRead {
            revision: read.revision,
            document: Some(zeno_proto::CanvasDocument {
                kind,
                body: document.body,
                title: document.title,
                image_type: document.image_type,
                machine: document.daemon,
            }),
            script_errors: read.script_errors.map(roster_script_errors),
        })),
    })
}

/// A daemon's answer to a change, as the window's own answer.
fn changed(answer: daemon_proto::Answer) -> Response {
    match answer.outcome() {
        daemon_proto::Outcome::Done | daemon_proto::Outcome::AlreadySo => ok(),
        _ => failure(answer.reason),
    }
}

// ---------------------------------------------------------------------------------------------
// The daemons on this machine

/// How long a daemon that answered its handshake gets to say what it holds. Short, because a
/// census of twenty records that waited a minute on each stuck daemon would not finish.
const CENSUS_PATIENCE: Duration = Duration::from_secs(5);

/// Every daemon Zeno recorded starting on this machine, dialed from here: the census a window
/// answers `zeno daemons` with, without the window's part, which is saying which of them it is
/// attached to.
fn read_daemons(environment: &BTreeMap<String, String>) -> Response {
    let directory = environment::zeno_home(environment)
        .map(|home| environment::daemon_records(Path::new(&home)));
    let daemons = directory
        .as_deref()
        .map(|directory| {
            let records = read_directory(directory).into_iter().map(|(_, record)| record);
            zeno_core::daemons::census(records, &Dialed)
        })
        .unwrap_or_default()
        .into_iter()
        .map(known_daemon)
        .collect();
    Response {
        payload: Some(response::Payload::Daemons(zeno_proto::Daemons {
            daemons,
            remembered: directory.is_some(),
            answered_without_window: true,
        })),
    }
}

fn known_daemon(census: Census) -> zeno_proto::KnownDaemon {
    let (panes, directories, holdings_unknown) = match census.holding {
        Holding::Known { panes, directories } => (panes, directories, String::new()),
        Holding::Unknown(why) => (0, Vec::new(), why),
        Holding::NotAsked => (0, Vec::new(), String::new()),
    };
    zeno_proto::KnownDaemon {
        socket: census.socket,
        started: i64::try_from(census.started).unwrap_or(i64::MAX),
        state: census.state.as_str().to_string(),
        panes,
        directories,
        attached_here: false,
        version: census.version,
        holdings_unknown,
    }
}

/// The census's four questions, put over this CLI's own connections.
struct Dialed;

impl Dial for Dialed {
    fn exists(&self, socket: &str) -> bool {
        Path::new(socket).exists()
    }

    fn listening(&self, socket: &str) -> bool {
        UnixStream::connect(socket).is_ok()
    }

    fn welcome(&self, socket: &str) -> Option<String> {
        daemon::connect_welcomed(Path::new(socket), ConnectionKind::Control)
            .ok()
            .map(|(_, welcome)| welcome.daemon_version)
    }

    fn holding(&self, socket: &str) -> Result<(u32, Vec<String>), String> {
        let snapshot = snapshot_within(Path::new(socket), CENSUS_PATIENCE).map_err(|trouble| {
            format!("asking what it holds failed: {}", trouble.detail().trim_end_matches('.'))
        })?;
        let directories = snapshot.panes.iter().map(|pane| pane.directory.clone()).collect();
        Ok((u32::try_from(snapshot.panes.len()).unwrap_or(u32::MAX), directories))
    }
}

// ---------------------------------------------------------------------------------------------
// What the daemon holds, as a window would describe it

/// The word a window paints for a pane, from the daemon's record alone
/// ([`daemon_proto::Pane::told_state`]). With no window, nobody has shown a finished pane.
pub fn state_of(pane: &daemon_proto::Pane) -> AgentState {
    word_for(pane.told_state())
}

fn word_for(state: daemon_proto::PaneState) -> AgentState {
    match state {
        daemon_proto::PaneState::Unknown => AgentState::Unknown,
        daemon_proto::PaneState::Working => AgentState::Working,
        daemon_proto::PaneState::Blocked => AgentState::Blocked,
        daemon_proto::PaneState::Idle => AgentState::Idle,
        daemon_proto::PaneState::Waiting => AgentState::Waiting,
        daemon_proto::PaneState::Stuck => AgentState::Stuck,
        daemon_proto::PaneState::Done => AgentState::Done,
        daemon_proto::PaneState::Crashed => AgentState::Crashed,
    }
}

fn since_ms_of(pane: &daemon_proto::Pane) -> i64 {
    let since_ms = pane.asks.as_ref().map(|asks| asks.since_ms).or(pane.state_since_ms);
    since_ms.map_or(0, |since| i64::try_from(since).unwrap_or(i64::MAX))
}

fn pane_state(daemon_id: &str, pane: &daemon_proto::Pane) -> zeno_proto::PaneStateChanged {
    let facts = pane.facts.clone().unwrap_or_default();
    let said = facts != daemon_proto::AgentFacts::default();
    let program = pane.program_status_view();
    let state = state_of(pane).as_str();
    let source = pane.state_source().as_str();
    zeno_proto::PaneStateChanged {
        daemon_id: daemon_id.to_string(),
        pane_id: pane.pane.clone(),
        state: state.to_string(),
        state_source: zeno_proto::PaneStateSource::from_detector(source).into(),
        decorations: pane
            .decorations
            .iter()
            .map(|decoration| zeno_proto::PaneDecoration {
                plugin: decoration.plugin.clone(),
                key: decoration.key.clone(),
                kind: decoration.kind,
                text: decoration.text.clone(),
                tone: decoration.tone,
                progress_percent: decoration.progress_percent,
                color: decoration.color.clone().unwrap_or_default(),
            })
            .collect(),
        program_status: (!program.records.is_empty()).then(|| {
            Box::new(zeno_proto::PaneProgramStatus {
                display_id: program.display_id,
                records: program
                    .records
                    .into_iter()
                    .map(|report| zeno_proto::ProgramStatus {
                        id: report.id,
                        state: zeno_proto::program_status::State::from_label(report.state).into(),
                        kind: zeno_proto::program_status::Kind::from_label(report.kind).into(),
                        progress_percent: report.progress_percent,
                        app: report.app,
                        title: report.title,
                        message: report.message,
                        since_ms: report.since_ms,
                        source: report.source.to_string(),
                    })
                    .collect(),
            })
        }),
        // Read from the daemon itself, so it answered.
        last_state: String::new(),
        // Zero, which reads as no time, while the daemon did not see the state begin.
        state_since_ms: since_ms_of(pane),
        asks: pane.asks.as_ref().map(|asks| {
            Box::new(zeno_proto::PaneAsks {
                r#type: asks.r#type.clone(),
                title: asks.title.clone(),
                agent_state: word_for(pane.shown_state()).as_str().to_string(),
            })
        }),
        label: label_of(pane),
        reported: pane.state_reported,
        unreadable: pane.screen_unreadable,
        prompt_covered_by: pane.prompt_covered_by.clone(),
        wake_held: pane.wake_held.clone(),
        facts: said.then(|| {
            Box::new(zeno_proto::AgentFacts {
                context_used: facts.context_used,
                context_tokens: facts.context_tokens,
                context_window_tokens: facts.context_window_tokens,
                subagents: facts.subagents,
                model: facts.model.unwrap_or_default(),
                effort: facts.effort.unwrap_or_default(),
                cost_usd: facts.cost_usd,
                waiting: facts.waiting.unwrap_or_default(),
                other: facts.other.into_iter().collect(),
            })
        }),
        progress: None,
        rang: false,
        adapter: adapter_of(pane).as_str().to_string(),
        unread_input: pane.unread_input.as_ref().map(|unread| {
            Box::new(zeno_proto::UnreadInput {
                number: unread.number,
                bytes: unread.bytes,
                since_ms: i64::try_from(unread.since_ms).unwrap_or(i64::MAX),
                program: unread.program.clone(),
                pid: unread.pid,
            })
        }),
        session_id: pane.session.clone().unwrap_or_default(),
        resume: pane.resume.as_ref().map(|resume| {
            Box::new(zeno_proto::SessionResume {
                command: resume.command.clone(),
                uncarried: resume.uncarried.clone().unwrap_or_default(),
            })
        }),
        compaction: pane.queued_compaction().as_str().to_string(),
        thresholds: pane_thresholds(pane).map(Box::new),
        clearable: pane.agent_clears,
        markable_unread: pane.harness.is_some() && state_of(pane) == AgentState::Idle,
        idle_since_ms: pane.idle_since_ms,
        last_input_at_ms: pane.last_input_at_ms,
        context_generation: pane.context_generation,
        episodes: Some(Box::new(zeno_proto::PaneEpisodes::from(&pane.episodes()))),
    }
}

fn adapter_of(pane: &daemon_proto::Pane) -> Adapter {
    match pane.adapter() {
        daemon_proto::Adapter::Unsaid => Adapter::Unsaid,
        daemon_proto::Adapter::Reporting => Adapter::Reporting,
        daemon_proto::Adapter::Silent => Adapter::Silent,
        daemon_proto::Adapter::None => Adapter::None,
    }
}

/// What a machine is called when no window has named it: its host name.
fn this_machine() -> String {
    let host = zeno_core::host::name();
    if host.is_empty() { "this-machine".to_string() } else { host }
}

/// Every tab and pane the daemon holds, in the shape of a window's answer.
fn window_of(snapshot: &daemon_proto::Snapshot, socket: &Path) -> zeno_proto::Window {
    let machine = this_machine();
    let records: BTreeMap<&str, &daemon_proto::Pane> =
        snapshot.panes.iter().map(|pane| (pane.pane.as_str(), pane)).collect();
    let quick = snapshot.panes.iter().find(|pane| pane.quick_terminal);
    let backing_tab = quick.and_then(|pane| tab_holding(snapshot, &pane.pane));
    let (hidden, shown): (Vec<&daemon_proto::Tab>, Vec<&daemon_proto::Tab>) =
        snapshot.tabs.iter().filter(|tab| backing_tab != Some(*tab)).partition(|tab| tab.hidden);
    let roster_tab = |tab| roster_tab(tab, &machine, &records);
    let mut tabs: Vec<_> = shown.into_iter().map(roster_tab).collect();
    let mut hidden: Vec<_> = hidden.into_iter().map(roster_tab).collect();
    let ranks = zeno_core::helpers::order(
        tabs.iter()
            .chain(&hidden)
            .flat_map(|tab| {
                tab.panes.iter().filter(|pane| !pane.parent.is_empty()).map(|pane| {
                    (tab.tab_id.as_str(), pane.daemon_id.as_str(), pane.pane_id.as_str())
                })
            })
            .collect(),
    );
    let ranks: BTreeMap<_, _> =
        ranks.into_iter().map(|(id, rank)| (id.to_string(), rank)).collect();
    for pane in tabs.iter_mut().chain(&mut hidden).flat_map(|tab| &mut tab.panes) {
        if let Some(rank) = ranks.get(&pane.pane_id) {
            pane.helper_order = u32::try_from(*rank).unwrap_or_default();
        }
    }
    let directories: BTreeSet<String> = snapshot
        .panes
        .iter()
        .map(|pane| pane.directory.clone())
        .filter(|cwd| !cwd.is_empty())
        .collect();
    zeno_proto::Window {
        quick_terminal: quick.map(|pane| {
            Box::new(zeno_proto::QuickTerminalStatus {
                daemon_id: machine.clone(),
                pane_id: pane.pane.clone(),
                callsign: pane.callsign.clone().unwrap_or_default(),
                visible: false,
            })
        }),
        roster: Some(zeno_proto::RosterChanged {
            tabs,
            hidden,
            ..zeno_proto::RosterChanged::default()
        }),
        panes: snapshot
            .panes
            .iter()
            .filter(|pane| pane.is_terminal() || pane.asks.is_some())
            .map(|pane| pane_state(&machine, pane))
            .collect(),
        daemons: vec![zeno_proto::Machine {
            daemon_id: machine,
            socket: socket.display().to_string(),
            panes: u32::try_from(snapshot.panes.len()).unwrap_or(u32::MAX),
            directories: directories.into_iter().collect(),
            state: "connected".to_string(),
            ..zeno_proto::Machine::default()
        }],
        parent_callsigns: snapshot
            .panes
            .iter()
            .filter_map(|pane| {
                let parent = pane.parent.as_deref()?;
                Some((parent.to_string(), callsign_in(snapshot, parent)?.to_string()))
            })
            .collect(),
        ..zeno_proto::Window::default()
    }
}

fn roster_tab(
    tab: &daemon_proto::Tab,
    machine: &str,
    records: &BTreeMap<&str, &daemon_proto::Pane>,
) -> zeno_proto::RosterTab {
    let floating = if tab.hidden { Vec::new() } else { local_floats(tab) };
    let own = tab.root.as_ref().and_then(own_panes);
    zeno_proto::RosterTab {
        daemon_ids: vec![machine.to_string()],
        tab_id: tab.tab.clone(),
        label: tab.label.as_ref().and_then(|label| label.text.clone()).unwrap_or_default(),
        given_name: tab.label.as_ref().and_then(|label| label.text.clone()).unwrap_or_default(),
        color: tab.color.as_ref().and_then(|color| color.value.clone()).unwrap_or_default(),
        zoomed_pane_ids: local_zoom(tab, own.as_ref()),
        tab_tile_count: local_tile_count(own.as_ref()),
        panes: local_members(tab)
            .into_iter()
            .map(|pane| {
                let record = records.get(pane.as_str());
                let made_with = record.and_then(|record| {
                    let builtin = || record.content().and_then(daemon_proto::PaneType::builtin);
                    record.r#type.clone().or_else(builtin)
                });
                zeno_proto::RosterPane {
                    daemon_id: machine.to_string(),
                    label: record.map_or_else(String::new, |record| label_of(record)),
                    beside_callsign: record
                        .map_or_else(String::new, |record| beside_callsign(record)),
                    given_name: record.and_then(|record| record.name.clone()).unwrap_or_default(),
                    color: record.and_then(|record| record.color.clone()).unwrap_or_default(),
                    name: record
                        .and_then(|record| record.name_or_callsign())
                        .map(str::to_string)
                        .unwrap_or_default(),
                    callsign: record.and_then(|record| record.callsign.clone()).unwrap_or_default(),
                    subtitle: record.map_or_else(String::new, |record| record.title.clone()),
                    quiet: record.is_some_and(|record| record.quiet),
                    parent: record.and_then(|record| record.parent.clone()).unwrap_or_default(),
                    kind: record.and_then(|record| roster_kind(record)),
                    r#type: made_with.as_ref().map(|held| held.name.clone()).unwrap_or_default(),
                    type_source: made_with.map(|held| held.source).unwrap_or_default(),
                    type_title: record
                        .map_or_else(String::new, |record| record.type_title.trim().to_string()),
                    floating: floating.iter().find(|(id, _)| *id == pane).map(|(_, float)| *float),
                    pane_id: pane,
                    ..zeno_proto::RosterPane::default()
                }
            })
            .collect(),
        ..zeno_proto::RosterTab::default()
    }
}

fn local_floats(tab: &daemon_proto::Tab) -> Vec<(&str, zeno_proto::FloatPlacement)> {
    tab.floating
        .iter()
        .flat_map(|floating| floating.panes.iter())
        .enumerate()
        .filter_map(|(index, float)| {
            let daemon_proto::floating_pane::Member::Pane(pane) = float.member.as_ref()? else {
                return None;
            };
            let bounds = float.bounds.as_ref()?;
            Some((
                pane.as_str(),
                zeno_proto::FloatPlacement {
                    bounds: Some(zeno_proto::FloatingBounds {
                        x_fraction: bounds.x_fraction,
                        y_fraction: bounds.y_fraction,
                        width_fraction: bounds.width_fraction,
                        height_fraction: bounds.height_fraction,
                    }),
                    minimized: float.minimized,
                    stack_index: u32::try_from(index).unwrap_or(u32::MAX),
                },
            ))
        })
        .collect()
}

fn roster_kind(pane: &daemon_proto::Pane) -> Option<zeno_proto::roster_pane::Kind> {
    use zeno_proto::roster_pane::Kind;
    Some(match pane.kind.as_ref()? {
        daemon_proto::pane::Kind::Terminal(_) => Kind::Terminal(zeno_proto::Terminal {}),
        daemon_proto::pane::Kind::Rows(_) => Kind::Rows(zeno_proto::Rows {}),
        daemon_proto::pane::Kind::Canvas(canvas) => Kind::Canvas(zeno_proto::CanvasInfo {
            revision: canvas.revision,
            kind: roster_canvas_kind(canvas.kind()),
            title: canvas.title.clone(),
        }),
        daemon_proto::pane::Kind::Conversation(target) => {
            Kind::Conversation(zeno_proto::ConversationTarget {
                daemon: target.daemon.clone(),
                group: target.group.clone(),
            })
        }
    })
}

/// Every tab's tree, every pane's place in it and every pane's size, for a layout asked of the
/// daemon with no window.
///
/// Each tab is the one machine's own panes, because with no window there is no second machine to
/// merge them with. The places are the window's own arithmetic over that one part
/// ([`places_in`]), so a frame here means what it means from a window. A daemon too old to say
/// its panes' sizes leaves them unknown.
fn lay_out(window: &mut zeno_proto::Window, snapshot: &daemon_proto::Snapshot, socket: &Path) {
    let machine = window.daemons.first().map(|daemon| daemon.daemon_id.clone()).unwrap_or_default();
    window.layouts = snapshot
        .tabs
        .iter()
        .map(|tab| {
            let own = tab.root.as_ref().and_then(own_panes);
            let zoomed = local_zoom(tab, own.as_ref());
            (tab, own, zoomed)
        })
        .map(|(tab, own, zoomed)| zeno_proto::TabLayout {
            tab_id: tab.tab.clone(),
            tree: own.as_ref().and_then(|own| view_tree(own, &machine)),
            zoomed_pane_id: if zoomed.len() == 1 { zoomed[0].clone() } else { String::new() },
            zoomed_count: u32::try_from(zoomed.len()).unwrap_or(u32::MAX),
            zoomed_pane_ids: zoomed,
            tab_tile_count: local_tile_count(own.as_ref()),
            floating: local_floats(tab)
                .into_iter()
                .map(|(pane, placement)| zeno_proto::ViewFloat {
                    leaf: Some(zeno_proto::ViewTree {
                        node: Some(zeno_proto::view_tree::Node::Pane(zeno_proto::ViewTreePane {
                            daemon_id: machine.clone(),
                            pane: Some(zeno_proto::ViewPane {
                                pane_id: pane.to_string(),
                                ..Default::default()
                            }),
                        })),
                    }),
                    placement: Some(placement),
                })
                .collect(),
            places: own
                .as_ref()
                .and_then(|own| core_node(own, &DaemonId::new(&machine)))
                .map(|root| {
                    places_in(&root, Rect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 })
                        .into_iter()
                        .map(|(pane, rect)| zeno_proto::PanePlace {
                            daemon_id: machine.clone(),
                            pane_id: pane.pane.to_string(),
                            x: rect.x,
                            y: rect.y,
                            width: rect.width,
                            height: rect.height,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..zeno_proto::TabLayout::default()
        })
        .collect();
    window.grids = grids(socket)
        .into_iter()
        .map(|(pane, grid)| zeno_proto::PaneGrid {
            daemon_id: machine.clone(),
            pane_id: pane,
            cols: grid.cols,
            rows: grid.rows,
        })
        .collect();
}

/// A daemon's tree with only its own panes in it: a pane on another machine (MIP-8, Fencil:
/// spanning-tab-replicated-tree-with-foreign-leaves) is one this
/// daemon cannot describe, so its split gives way to its sibling, as a window's mirror does.
fn own_panes(node: &daemon_proto::Node) -> Option<daemon_proto::Node> {
    match node.node.as_ref()? {
        daemon_proto::node::Node::Pane(_) => Some(node.clone()),
        daemon_proto::node::Node::Foreign(_) => None,
        daemon_proto::node::Node::Split(split) => {
            let first = split.first.as_deref().and_then(own_panes);
            let second = split.second.as_deref().and_then(own_panes);
            match (first, second) {
                (Some(first), Some(second)) => Some(daemon_proto::Node {
                    node: Some(daemon_proto::node::Node::Split(Box::new(daemon_proto::Split {
                        first: Some(Box::new(first)),
                        second: Some(Box::new(second)),
                        ..(**split).clone()
                    }))),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

fn local_zoom(tab: &daemon_proto::Tab, own: Option<&daemon_proto::Node>) -> Vec<String> {
    tab.zoomed
        .iter()
        .chain(&tab.zoomed_panes)
        .filter(|pane| own.is_some_and(|root| names(root, pane)))
        .cloned()
        .collect()
}

fn local_tile_count(own: Option<&daemon_proto::Node>) -> u32 {
    match own.and_then(|node| node.node.as_ref()) {
        Some(daemon_proto::node::Node::Pane(_)) => 1,
        Some(daemon_proto::node::Node::Split(split)) => {
            local_tile_count(split.first.as_deref()) + local_tile_count(split.second.as_deref())
        }
        _ => 0,
    }
}

fn names(node: &daemon_proto::Node, pane: &str) -> bool {
    match &node.node {
        Some(daemon_proto::node::Node::Pane(leaf)) => leaf == pane,
        Some(daemon_proto::node::Node::Split(split)) => {
            [&split.first, &split.second].into_iter().flatten().any(|child| names(child, pane))
        }
        Some(daemon_proto::node::Node::Foreign(_)) | None => false,
    }
}

/// A daemon's tree as the core places one, from [`own_panes`], each leaf on `machine`.
fn core_node(node: &daemon_proto::Node, machine: &DaemonId) -> Option<ViewTree> {
    Some(match node.node.as_ref()? {
        daemon_proto::node::Node::Pane(pane) => ViewTree::Pane {
            daemon: machine.clone(),
            pane: ViewPane {
                id: PaneId::new(pane),
                zoom_selected: false,
                canvas: None,
                conversation: None,
                link_socket_path: None,
                font_size_offset: 0,
                bridge_restarts: 0,
            },
        },
        daemon_proto::node::Node::Split(split) => ViewTree::Split {
            axis: match split.axis() {
                daemon_proto::Axis::Rows => SplitAxis::Rows,
                daemon_proto::Axis::Columns | daemon_proto::Axis::Unspecified => SplitAxis::Columns,
            },
            ratio: split.ratio,
            first: Box::new(core_node(split.first.as_deref()?, machine)?),
            second: Box::new(core_node(split.second.as_deref()?, machine)?),
        },
        daemon_proto::node::Node::Foreign(_) => return None,
    })
}

/// A daemon's tree in a window's vocabulary, from [`own_panes`], each leaf on `machine`.
fn view_tree(node: &daemon_proto::Node, machine: &str) -> Option<zeno_proto::ViewTree> {
    let node = match node.node.as_ref()? {
        daemon_proto::node::Node::Pane(pane) => {
            zeno_proto::view_tree::Node::Pane(zeno_proto::ViewTreePane {
                daemon_id: machine.to_string(),
                pane: Some(zeno_proto::ViewPane {
                    pane_id: pane.clone(),
                    ..zeno_proto::ViewPane::default()
                }),
            })
        }
        daemon_proto::node::Node::Split(split) => {
            zeno_proto::view_tree::Node::Split(Box::new(zeno_proto::ViewTreeSplit {
                axis: match split.axis() {
                    daemon_proto::Axis::Rows => "rows",
                    daemon_proto::Axis::Columns | daemon_proto::Axis::Unspecified => "columns",
                }
                .to_string(),
                ratio: split.ratio,
                first: split
                    .first
                    .as_deref()
                    .and_then(|first| view_tree(first, machine))
                    .map(Box::new),
                second: split
                    .second
                    .as_deref()
                    .and_then(|second| view_tree(second, machine))
                    .map(Box::new),
            }))
        }
        daemon_proto::node::Node::Foreign(_) => return None,
    };
    Some(zeno_proto::ViewTree { node: Some(node) })
}

/// Every pane's size, or none from a daemon that cannot say.
fn grids(socket: &Path) -> BTreeMap<String, daemon_proto::Grid> {
    let asked = asked(
        socket,
        daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(daemon_proto::session_request::Request::ReadGrids(
                daemon_proto::session_request::ReadGrids {},
            )),
        }),
    );
    match asked.ok().and_then(|answer| answer.detail) {
        Some(daemon_proto::answer::Detail::Grids(grids)) => grids.panes.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}

/// A tab's panes, first to last as its tree lays them out.
fn panes_of(node: Option<&daemon_proto::Node>, into: &mut Vec<String>) {
    match node.and_then(|node| node.node.as_ref()) {
        Some(daemon_proto::node::Node::Pane(pane)) => into.push(pane.clone()),
        Some(daemon_proto::node::Node::Split(split)) => {
            panes_of(split.first.as_deref(), into);
            panes_of(split.second.as_deref(), into);
        }
        Some(daemon_proto::node::Node::Foreign(_)) | None => {}
    }
}

fn local_members(tab: &daemon_proto::Tab) -> Vec<String> {
    let mut panes = Vec::new();
    panes_of(tab.root.as_ref(), &mut panes);
    panes.extend(tab.floating.iter().flat_map(|floats| &floats.panes).filter_map(|float| {
        match &float.member {
            Some(daemon_proto::floating_pane::Member::Pane(pane)) => Some(pane.clone()),
            _ => None,
        }
    }));
    panes
}

/// What to call a pane in a row: the name somebody gave it, or its word and its directory, as a
/// window's row reads (`zeno_core::roster::pane_label`) less the harness, which only a window's
/// detection names here.
fn label_of(pane: &daemon_proto::Pane) -> String {
    let given = pane.name.as_deref().map(str::trim).filter(|label| !label.is_empty());
    match (given, pane.callsign.as_deref().filter(|word| !word.is_empty())) {
        (Some(given), _) => given.to_string(),
        (None, Some(word)) => match beside_callsign(pane) {
            beside if beside.is_empty() => word.to_string(),
            beside => format!("{word} · {beside}"),
        },
        (None, None) => beside_callsign(pane),
    }
}

/// What follows a pane's callsign on its row: the name somebody gave it, the title its type gives
/// one that runs no agent, or its directory.
fn beside_callsign(pane: &daemon_proto::Pane) -> String {
    let titled = pane.harness.is_none().then_some(pane.type_title.as_str());
    [pane.name.as_deref(), titled]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|said| !said.is_empty())
        .map_or_else(|| directory_name(&pane.directory), str::to_string)
}

/// The last part of a directory, which is what a window calls a pane nobody named.
fn directory_name(cwd: &str) -> String {
    cwd.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string()
}

// ---------------------------------------------------------------------------------------------
// Watching

/// A watch on the daemon's panes, answering as a window's watch does (`zeno-seam`'s
/// `watch.rs`): a condition rather than an event, `idle` met by `done`, a named pane that closes
/// ending a wait with a failure, and with no panes named, every pane including new ones.
#[derive(Debug)]
pub struct Watching {
    stream: UnixStream,
    socket: PathBuf,
    machine: String,
    panes: Option<BTreeSet<String>>,
    until: Until,
    /// Whether a tab's arrangement changing is news, for a layout being drawn again.
    layout: bool,
    /// What was last said about each pane, so a record that changed in some other way is not
    /// said again.
    sent: BTreeMap<String, Said>,
    ready: std::collections::VecDeque<Response>,
    ended: bool,
}

/// Starts watching, or says why it cannot, before anything is watched.
pub fn follow(
    request: &Request,
    environment: &BTreeMap<String, String>,
) -> Result<Watching, Trouble> {
    let Some(request::Payload::WatchPanes(watch)) = &request.payload else {
        return Err(Trouble::Refused(
            "only a watch on panes follows the daemon; this is a bug in zeno.".to_string(),
        ));
    };
    let until = Until::parse(&watch.until, watch.context_at_least).map_err(Trouble::Refused)?;
    let socket = daemon::socket_or_refusal(environment)?;
    let mut stream = daemon::connect(&socket, ConnectionKind::Control)?;
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let subscribe = daemon_proto::Request {
        id: 1,
        service: Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(daemon_proto::session_request::Request::Subscribe(
                daemon_proto::session_request::Subscribe::default(),
            )),
        })),
    };
    daemon::send(&mut stream, &socket, &subscribe)?;
    let snapshot = loop {
        match connection::receive::<daemon_proto::ControlMessage>(&mut stream) {
            Ok(Some(daemon_proto::ControlMessage {
                message: Some(daemon_proto::control_message::Message::Answer(answer)),
            })) => match answer.detail {
                Some(daemon_proto::answer::Detail::Snapshot(snapshot)) => break snapshot,
                _ => {
                    return Err(Trouble::Refused(format!(
                        "the zeno-daemon at {} would not be watched: {}",
                        socket.display(),
                        answer.reason
                    )));
                }
            },
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                return Err(Trouble::Unreachable(format!(
                    "the zeno-daemon at {} hung up before the watch began.",
                    socket.display()
                )));
            }
        }
    };
    let mut pane_ids = watch.pane_ids.clone();
    addressed(&mut pane_ids.iter_mut().collect::<Vec<_>>(), &snapshot)?;
    let panes = if pane_ids.is_empty() {
        None
    } else {
        for named in &pane_ids {
            let Some(pane) = snapshot.panes.iter().find(|pane| &pane.pane == named) else {
                return Err(Trouble::Refused(not_held_said(&socket, named, "watched")));
            };
            if let Some(why) = no_state(pane) {
                return Err(Trouble::Refused(why));
            }
        }
        Some(pane_ids.into_iter().collect())
    };
    let mut watching = Watching {
        stream,
        socket,
        machine: this_machine(),
        panes,
        until,
        layout: watch.layout,
        sent: BTreeMap::new(),
        ready: std::collections::VecDeque::new(),
        ended: false,
    };
    watching.begin(&snapshot.panes);
    Ok(watching)
}

/// Why nobody can wait for the pane's agent state, or None for a pane that has one.
fn no_state(pane: &daemon_proto::Pane) -> Option<String> {
    use daemon_proto::pane::Kind;
    let name = pane.callsign.as_deref().or(pane.name.as_deref()).unwrap_or(&pane.pane);
    let why = match pane.kind {
        Some(Kind::Terminal(_)) => return None,
        Some(Kind::Canvas(_)) => canvas::terminal_refusal(name),
        Some(Kind::Conversation(_)) => {
            format!("pane {name} is a conversation and has no terminal")
        }
        Some(Kind::Rows(_)) => format!("pane {name} holds rows, and no program runs in it"),
        None => format!("pane {name} has an unknown kind"),
    };
    let type_name = pane.r#type.as_ref().map(|held| held.name.as_str());
    let address = pane.callsign.as_deref().unwrap_or(&pane.pane);
    Some(PaneType::no_state(type_name, why, address))
}

/// The state, since when, what covers the prompt, and what the pane's type asks.
type Said = (String, i64, Option<String>, Option<String>);

fn watch_key(pane: &daemon_proto::Pane) -> Said {
    let asks = pane.asks.as_ref().map(|asks| asks.title.clone());
    if pane.harness.is_none()
        && let Some(program) = pane.display_program_status()
    {
        return (
            program.state().as_str().to_string(),
            i64::try_from(program.since_ms).unwrap_or(i64::MAX),
            pane.prompt_covered_by.clone(),
            asks,
        );
    }
    let state = state_of(pane).as_str().to_string();
    (state, since_ms_of(pane), pane.prompt_covered_by.clone(), asks)
}

impl Watching {
    /// The first picture: everything, for a watch with nothing to wait for; for a wait, the
    /// panes already there and the end, if any are.
    fn begin(&mut self, panes: &[daemon_proto::Pane]) {
        let watched: Vec<&daemon_proto::Pane> =
            panes.iter().filter(|pane| self.watches(pane)).collect();
        for pane in &watched {
            self.sent.insert(pane.pane.clone(), watch_key(pane));
        }
        if !self.until.is_wait() {
            for pane in watched {
                self.ready.push_back(self.said(pane));
            }
            return;
        }
        let arrived: Vec<&daemon_proto::Pane> =
            watched.iter().copied().filter(|pane| self.arrived(pane)).collect();
        if !arrived.is_empty() {
            for pane in arrived {
                self.ready.push_back(self.said(pane));
            }
            self.last(Response { payload: Some(response::Payload::Ok(zeno_proto::Ok::default())) });
            return;
        }
        if let Some(stranded) = watched.into_iter().find_map(|pane| self.stranded(pane)) {
            self.last(stranded);
        }
    }

    /// The refusal ending a wait on a pane that went stuck, on the window's terms
    /// (`zeno_seam::watch`): only a pane the wait names.
    fn stranded(&self, pane: &daemon_proto::Pane) -> Option<Response> {
        let named = self.panes.as_ref().is_some_and(|panes| panes.contains(&pane.pane));
        if !named || !self.until.stranded(state_of(pane)) {
            return None;
        }
        let program =
            pane.unread_input.as_ref().map(|unread| (unread.program.as_str(), unread.bytes));
        Some(failure(self.until.stranded_because(&pane.pane, program)))
    }

    fn said(&self, pane: &daemon_proto::Pane) -> Response {
        let mut state = pane_state(&self.machine, pane);
        if pane.harness.is_none()
            && let Some(program) = pane.display_program_status()
        {
            state.state = program.state().as_str().to_string();
            state.state_since_ms = i64::try_from(program.since_ms).unwrap_or(i64::MAX);
        }
        // As from a window: a wait prints the pane that got there and nothing else.
        if self.until.is_wait() {
            state.label.clear();
        }
        Response { payload: Some(response::Payload::PaneState(state)) }
    }

    fn last(&mut self, response: Response) {
        self.ready.push_back(response);
        self.ended = true;
    }

    fn watches(&self, pane: &daemon_proto::Pane) -> bool {
        // One with no terminal has a state only while its type asks, and is heard once more after.
        let has_state =
            pane.is_terminal() || pane.asks.is_some() || self.sent.contains_key(&pane.pane);
        has_state && self.panes.as_ref().is_none_or(|panes| panes.contains(&pane.pane))
    }

    fn arrived(&self, pane: &daemon_proto::Pane) -> bool {
        let displayed = pane
            .harness
            .is_none()
            .then(|| pane.display_program_status().map(|report| report.state().as_str()))
            .flatten();
        let context_used = pane.facts.as_ref().and_then(|facts| facts.context_used);
        self.until.met_displayed(state_of(pane), displayed, context_used, pane.queued_compaction())
    }

    fn changed(&mut self, pane: &daemon_proto::Pane) {
        if self.ended || !self.watches(pane) {
            return;
        }
        let now = watch_key(pane);
        let again = self.sent.get(&pane.pane) == Some(&now);
        self.sent.insert(pane.pane.clone(), now);
        if !self.until.is_wait() {
            if !again {
                self.ready.push_back(self.said(pane));
            }
            return;
        }
        // Not deduplicated: a wait on context is met by a report that changes the agent's facts
        // and leaves its state where it was.
        if self.arrived(pane) {
            self.ready.push_back(self.said(pane));
            self.last(Response { payload: Some(response::Payload::Ok(zeno_proto::Ok::default())) });
        } else if let Some(stranded) = self.stranded(pane) {
            self.last(stranded);
        }
    }

    fn closed(&mut self, pane: &str) {
        if self.ended {
            return;
        }
        let named = self.panes.as_ref().is_some_and(|panes| panes.contains(pane));
        let was_sent = self.sent.remove(pane).is_some();
        if !self.until.is_wait() {
            if named || was_sent {
                self.ready.push_back(Response {
                    payload: Some(response::Payload::PaneClosed(zeno_proto::PaneClosed {
                        daemon_id: self.machine.clone(),
                        pane_id: pane.to_string(),
                    })),
                });
            }
            return;
        }
        if named {
            self.last(failure(format!(
                "pane {pane} closed before it was {}, so there is nothing left to wait for. \
                 Whatever was running in it ended, or somebody closed it; `zeno window` lists \
                 what this machine still holds.",
                self.until.spelled()
            )));
        }
    }

    /// The next answer, waiting until `deadline` for it, or forever with none.
    pub fn next(&mut self, deadline: Option<Instant>) -> Result<Response, Ended> {
        loop {
            if let Some(response) = self.ready.pop_front() {
                return Ok(response);
            }
            let wait = deadline.map(|deadline| {
                deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
            });
            let _ = self.stream.set_read_timeout(wait);
            let message = connection::receive::<daemon_proto::ControlMessage>(&mut self.stream);
            match message {
                Ok(Some(daemon_proto::ControlMessage {
                    message: Some(daemon_proto::control_message::Message::Event(event)),
                })) => match event.event {
                    Some(daemon_proto::event::Event::PaneOpened(opened)) => {
                        if let Some(pane) = opened.pane {
                            self.changed(&pane);
                        }
                    }
                    Some(daemon_proto::event::Event::PaneChanged(changed)) => {
                        if let Some(pane) = changed.pane {
                            self.changed(&pane);
                        }
                    }
                    Some(daemon_proto::event::Event::PaneClosed(closed)) => {
                        self.closed(&closed.pane);
                    }
                    Some(
                        daemon_proto::event::Event::TabOpened(_)
                        | daemon_proto::event::Event::TabChanged(_)
                        | daemon_proto::event::Event::TabClosed(_),
                    ) if self.layout => {
                        self.ready.push_back(Response {
                            payload: Some(response::Payload::LayoutMoved(
                                zeno_proto::LayoutMoved {},
                            )),
                        });
                    }
                    _ => {}
                },
                Ok(Some(_)) => {}
                Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
                    return Err(Ended::TimedOut);
                }
                Ok(None) | Err(_) => return Err(self.hung_up()),
            }
        }
    }

    fn hung_up(&self) -> Ended {
        Ended::HungUp(format!(
            "the zeno-daemon at {} hung up in the middle of the watch, which is what a daemon \
             that stops or hands over to a new one does. Watching changed nothing, so run it \
             again.",
            self.socket.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_that_opens_on_another_machine_is_refused_by_that_machine_s_name() {
        let on = |daemon: &str, is_this| daemon_proto::OpensOn {
            daemon: daemon.into(),
            machine: "devenv".into(),
            is_this,
        };
        let why = elsewhere("notes.viewer", &on("d2", false)).unwrap();
        assert!(why.contains("notes.viewer opens on devenv"), "{why}");
        assert_eq!(elsewhere("notes.viewer", &on("d1", true)), None);
        assert_eq!(elsewhere("notes.viewer", &on("", false)), None);
    }

    fn pane(state: daemon_proto::AgentState, finished: bool, waiting: bool) -> daemon_proto::Pane {
        let mut pane = daemon_proto::Pane { finished_unseen: finished, ..Default::default() };
        pane.set_agent_state(state);
        if waiting {
            pane.facts = Some(daemon_proto::AgentFacts {
                waiting: Some("the gate".to_string()),
                ..Default::default()
            });
        }
        pane
    }

    #[test]
    fn a_pane_of_rows_is_listed_with_what_it_asks() {
        let asking = daemon_proto::Pane {
            pane: "p1".to_string(),
            kind: Some(daemon_proto::pane::Kind::Rows(daemon_proto::Rows::default())),
            title: "notes".to_string(),
            asks: Some(daemon_proto::PaneAsks {
                r#type: "files.browser".to_string(),
                title: "Delete notes.md?".to_string(),
                since_ms: 1,
            }),
            ..Default::default()
        };
        let quiet = daemon_proto::Pane { pane: "p2".to_string(), asks: None, ..asking.clone() };
        let snapshot = daemon_proto::Snapshot { panes: vec![asking, quiet], ..Default::default() };
        let window = window_of(&snapshot, Path::new("/tmp/daemon.sock"));
        let [listed] = &window.panes[..] else { panic!("{:?}", window.panes) };
        assert_eq!((listed.pane_id.as_str(), listed.state.as_str()), ("p1", "blocked"));
        assert_eq!(listed.asks.as_ref().unwrap().title, "Delete notes.md?");
    }

    #[test]
    fn a_pane_is_labelled_by_its_name_then_the_title_of_its_type() {
        let shell = daemon_proto::Pane {
            callsign: Some("otter".to_string()),
            directory: "/src/zeno".to_string(),
            title: "zsh".to_string(),
            type_title: "3 failed".to_string(),
            ..Default::default()
        };
        assert_eq!(label_of(&shell), "otter · 3 failed");
        let agent = daemon_proto::Pane { harness: Some("claude".to_string()), ..shell.clone() };
        assert_eq!(label_of(&agent), "otter · zeno");
        let named = daemon_proto::Pane { name: Some("Tests".to_string()), ..shell.clone() };
        assert_eq!(label_of(&named), "Tests");
        let untitled = daemon_proto::Pane { type_title: String::new(), ..shell };
        assert_eq!(label_of(&untitled), "otter · zeno");
    }

    /// A pane is made with no window only on this machine: a window knows which machine its
    /// `--daemon` names, and nothing here does.
    #[test]
    fn a_pane_is_made_without_a_window_only_on_this_machine() {
        let asking = |split: zeno_proto::SplitPane| {
            can_answer(&Request::new(request::Payload::SplitPane(split)))
        };
        assert!(asking(zeno_proto::SplitPane { pane_id: "p1".into(), ..Default::default() }));
        assert!(!asking(zeno_proto::SplitPane {
            pane_id: "p1".into(),
            new_pane_daemon_id: "devenv".into(),
            ..Default::default()
        }));
        assert!(!asking(zeno_proto::SplitPane {
            daemon_id: "devenv".into(),
            ..Default::default()
        }));
    }

    #[test]
    fn only_a_local_canvas_open_uses_the_short_window_probe() {
        let asking = |open| can_answer(&Request::new(request::Payload::OpenCanvas(open)));
        let tab = |daemon: &str| {
            Some(open_canvas::Placement::NewTab(open_canvas::NewTab {
                daemon_id: daemon.to_string(),
                ..Default::default()
            }))
        };
        let local = zeno_proto::OpenCanvas { placement: tab(""), ..Default::default() };
        assert!(asking(local.clone()));
        assert!(!asking(zeno_proto::OpenCanvas { take_focus: true, ..local.clone() }));
        assert!(!asking(zeno_proto::OpenCanvas { placement: tab("devenv"), ..local }));
    }

    /// A pane cannot be made hidden and take the keyboard, refused in the window's words before
    /// any daemon is asked: the socket here does not exist.
    #[test]
    fn a_pane_made_hidden_and_focused_is_refused_as_a_window_refuses_it() {
        let split = zeno_proto::SplitPane {
            side: "down".into(),
            hidden: true,
            take_focus: true,
            ..Default::default()
        };
        let made = make_pane(Path::new("/nonexistent/daemon.sock"), &split, &BTreeMap::new());
        let Ok(Response { payload: Some(response::Payload::Failure(failure)) }) = made else {
            panic!("refused: {made:?}");
        };
        assert_eq!(failure.reason, zeno_core::making::HIDDEN_AND_FOCUSED);
    }

    /// The words a window paints, from a daemon's record with nobody having looked at it.
    #[test]
    fn a_pane_reads_as_a_window_would_paint_it() {
        use daemon_proto::AgentState as Daemon;
        let cases = [
            (Daemon::Working, false, false, "working"),
            (Daemon::Blocked, false, false, "blocked"),
            (Daemon::Idle, false, false, "idle"),
            (Daemon::Unknown, false, false, "unknown"),
            (Daemon::Idle, false, true, "waiting"),
            (Daemon::Idle, true, false, "done"),
            (Daemon::Unknown, true, false, "done"),
            // Busy again wins over a finish still recorded, and so does waiting.
            (Daemon::Working, true, false, "working"),
            (Daemon::Idle, true, true, "waiting"),
        ];
        for (daemon, finished, waiting, painted) in cases {
            assert_eq!(
                state_of(&pane(daemon, finished, waiting)).as_str(),
                painted,
                "{daemon:?}, finished unseen {finished}, waiting {waiting}"
            );
        }
    }
}
