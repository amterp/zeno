//! Keeps the workspace on the workstation's daemon and the windows here saying the same thing.
//!
//! Each window's composition stays the copy a person works on: a chord, a click or a tab switch
//! changes it at once and waits for no daemon. This module follows behind in both directions.
//!
//! **Out.** Whenever the windows' arrangements are saved, [`follow`] compares them with what
//! the daemon was last sent or said (`mirrored`) and queues one narrow request per difference.
//! A worker thread sends them one at a time and waits for each answer off the session's lock.
//! A newer request of the same kind for the same window or tab replaces one not yet sent.
//!
//! **In.** The daemon's workspace arrives in events and in every answer, and is kept as
//! `confirmed`. It is applied to the windows only while nothing is queued and no request is
//! unanswered ([`settle`]). A daemon sends the event a request caused before it answers the
//! request, so the echo of a person's own change is never applied over a later one of theirs,
//! a change made at the daemon by anything else is applied as soon as the queue is empty, and a
//! request the daemon refused is undone by the workspace its answer carries.
//!
//! **Away.** While the daemon is unreachable the queue is kept and the windows keep working.
//! The workspace a new connection reports replaces `confirmed` whatever its revision, the queue
//! is sent again, and the windows settle as above.
//!
//! The workstation's daemon is the first one on this machine to report a workspace. Until one
//! does, as with a daemon from before workspaces, nothing here runs and the arrangement files
//! are the only record, as they were. Nothing runs either in a Zeno given nowhere to keep
//! which window holds each tab: its windows share their tabs, and the workspace cannot say so.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeno_core::composition::workspace::{
    Display, FloatChange, Workspace, WorkspaceChange, WorkspaceShared, WorkspaceWindow, changes,
    placement,
};
use zeno_core::composition::{
    Composition, DaemonId, Endpoint, FontSizes, Frame, HeldWindow, PaneKey, Presentation, Saved,
    SavedTab, WindowName,
};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::mirror::Health;
use zeno_core::mirror::backend::TabId;
use zeno_daemon_client::control::CoreActionAsked;
use zeno_daemon_client::convert::workspace as wire;
use zeno_daemon_proto as daemon_proto;
use zeno_daemon_proto::install;

use super::{
    APPLIED_DAEMONS, SESSION, Session, WindowId, lifecycle, patience, publish,
    reconcile_every_daemon, window_floats,
};
use crate::ffi;
use crate::holding::named_after_a_process;
use crate::proto::{
    Event, RaiseWindow, ReopenWindow, WindowFrameChanged, WindowRect, WorkspaceChangeRefused, event,
};

/// How long a window's frame must go unchanged before the daemon is told it, so that a drag is
/// one request and one write of the daemon's file.
const FRAME_SETTLES_AFTER: Duration = Duration::from_millis(200);

/// How long quitting waits for the queue to empty. Without the wait the last tab switch or
/// frame before a quit may never reach the daemon, whose older account then replaces the
/// windows' own at the next launch.
const QUIT_WAITS: Duration = Duration::from_secs(1);

/// How long the worker waits for one answer before asking again.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How long the worker waits before asking again a daemon that is connected and did not answer.
const AGAIN_AFTER: Duration = Duration::from_millis(250);

/// The reason a daemon being replaced gives for refusing a request that changes anything
/// (`HANDING_OVER` in the daemon's `session/handoff.rs`).
const HANDING_OVER: &str =
    "the daemon is handing its panes to a new one; ask the new one once it serves";

/// [`FRAME_SETTLES_AFTER`] as a test set it.
static FRAME_SETTLES: Mutex<Option<Duration>> = Mutex::new(None);

pub(crate) fn set_frame_settle(after: Option<Duration>) {
    *poison::lock(&FRAME_SETTLES, "frame-settle") = after;
}

fn frame_settles_after() -> Duration {
    poison::lock(&FRAME_SETTLES, "frame-settle").unwrap_or(FRAME_SETTLES_AFTER)
}

/// Where a window sits, in logical points from the primary display's top left.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Placed {
    /// The frame the daemon records for the window: what a shell last reported, or what the
    /// daemon said when something else set it.
    frame: Option<Frame>,
    display_id: Option<String>,
}

impl Placed {
    pub(super) fn observe(
        &mut self,
        frame: Option<Frame>,
        display_id: Option<String>,
        by_system: bool,
        displays: &[Display],
    ) {
        let Some(frame) = frame else { return };
        let display_away = self.display_id.as_ref().is_some_and(|id| {
            Some(id) != display_id.as_ref()
                && !displays.is_empty()
                && !displays.iter().any(|display| &display.id == id)
        });
        if self.frame.is_none() || (!by_system && !display_away) {
            self.frame = Some(frame);
            self.display_id = display_id;
        }
    }
}

/// The session's half of the sync: both accounts of the workspace, and the requests owed.
#[derive(Debug, Default)]
pub(super) struct Sync {
    /// The daemon keeping the workspace. None until one reports a workspace.
    daemon: Option<DaemonId>,
    /// The workspace as the daemon last said it was.
    confirmed: Option<Workspace>,
    /// The windows as the daemon will hold them once it has taken everything queued.
    mirrored: Vec<WorkspaceWindow>,
    /// The windows as they are here: each open window from its arrangement, and each window
    /// not open here as the daemon or its arrangement file has it.
    records: BTreeMap<WindowName, WorkspaceWindow>,
    /// Each open window's part of what the windows share.
    parts: BTreeMap<WindowName, WorkspaceShared>,
    shared_sent: Option<WorkspaceShared>,
    /// The text sizes the windows and the daemon last both held. A pane whose size here differs
    /// from this one was sized here since, and any other takes the daemon's.
    sizes_agreed: FontSizes,
    /// The open windows the daemon's account has been applied to at least once. A window that
    /// opens between two settles sends nothing until it is one of these, so its arrangement
    /// file does not overwrite what the daemon holds for it.
    adopted: BTreeSet<WindowName>,
    /// The windows somebody opened after closing them, until the daemon's account is applied to
    /// them. That account may still have one closed, which its opening has overtaken.
    reopened: BTreeSet<WindowName>,
    /// The steps last sent because the windows could not take the daemon's account whole, kept
    /// to notice a daemon that keeps saying the same thing back.
    unsettled: Vec<WorkspaceChange>,
    /// The windows the record of holders had a row for when the accounts were last taken. One
    /// of these with no row now was dropped here and is forgotten at the daemon; a window the
    /// daemon holds that never was one is new, and is taken into the record.
    known: BTreeSet<WindowName>,
    /// Whether the accounts have been taken since the daemon was first heard. Until then
    /// `records` says nothing of the windows that are not open here, and a comparison with the
    /// daemon's account would read each of them as dropped.
    taken: bool,
    // A workspace close may take a trip through the shell before it actually closes.
    closing: BTreeSet<WindowName>,
    close_answers: BTreeMap<WindowName, CoreActionAsked>,
    applied_focus: Option<WindowName>,
    raising: Option<WindowName>,
    raise_sent: Option<WindowName>,
    pub(super) displays: Vec<Display>,
    /// What was last done about each floating pane whose two daemons disagreed
    /// ([`window_floats::settle`]).
    floats_asked: BTreeMap<PaneKey, zeno_core::window_float::Verdict>,
    refusal_notified: BTreeSet<WindowName>,
    queue: Arc<Queue>,
}

impl Sync {
    fn active(&self) -> bool {
        self.confirmed.is_some()
    }

    /// The daemon's text sizes with the changes made here since the two agreed.
    fn merged_sizes(&self, ours: &FontSizes) -> FontSizes {
        let theirs = self.confirmed.as_ref().map(|confirmed| &confirmed.shared.font_sizes);
        theirs.map_or_else(|| ours.clone(), |theirs| theirs.with_changes(&self.sizes_agreed, ours))
    }

    /// Takes a size read from an arrangement file as one the daemon already had its say on, so
    /// that a pane sized at the daemon while Zeno was not running keeps that size. A daemon
    /// holding no window has had no say, and is told the file's.
    pub(super) fn size_restored(&mut self, pane: &PaneKey, offset: i32) {
        if self.confirmed.as_ref().is_some_and(|confirmed| !confirmed.windows.is_empty()) {
            self.sizes_agreed.set(pane, offset);
        }
    }
}

/// The daemon keeping the workspace, once one has reported one.
pub(super) fn workstation(session: &Session) -> Option<DaemonId> {
    session.workspace.daemon.clone().filter(|_| session.workspace.active())
}

/// The identity of the daemon keeping the workspace, which a pane floating over one of its
/// windows names. None from a daemon that does not say.
/// Whether the daemon's workspace, as last confirmed, still has a window open. One it does not
/// name, or no workspace at all, has nothing against it.
pub(super) fn keeps_open(session: &Session, name: &WindowName) -> bool {
    session
        .workspace
        .confirmed
        .as_ref()
        .and_then(|confirmed| confirmed.window(name))
        .is_none_or(|window| window.open)
}

pub(super) fn identity(session: &Session) -> Option<String> {
    let confirmed = session.workspace.confirmed.as_ref()?;
    Some(confirmed.daemon_identity.clone()).filter(|identity| !identity.is_empty())
}

/// The daemon's account of the workspace while the windows here agree with it: every change
/// made here has been sent and answered, and its answer applied.
pub(super) fn settled(session: &Session) -> Option<&Workspace> {
    let sync = &session.workspace;
    if !sync.taken || sync.queue.lock().pending() {
        return None;
    }
    sync.confirmed.as_ref()
}

pub(super) fn asked(session: &Session) -> &BTreeMap<PaneKey, zeno_core::window_float::Verdict> {
    &session.workspace.floats_asked
}

pub(super) fn asked_mut(
    session: &mut Session,
) -> &mut BTreeMap<PaneKey, zeno_core::window_float::Verdict> {
    &mut session.workspace.floats_asked
}

/// Takes a floating pane out of every window's record, open here or not. [`follow`] then owes
/// the daemon the difference.
pub(super) fn drop_float(session: &mut Session, pane: &PaneKey) {
    for record in session.workspace.records.values_mut() {
        record.floating.retain(|float| &float.pane != pane);
        if record.focused_float.as_ref() == Some(pane) {
            record.focused_float = None;
        }
    }
}

/// Has the floating panes' two accounts compared on the worker's thread, which may wait on a
/// daemon where the thread a daemon's events arrive on may not.
pub(super) fn settle_floats_later(session: &Session) {
    if session.workspace.active() {
        session.workspace.queue.settle_later();
    }
}

impl Drop for Sync {
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// One request owed to the daemon.
#[derive(Debug, Clone, PartialEq)]
enum Owed {
    Change { change: WorkspaceChange, notify_refusal: bool },
    Focus(WindowName),
    Displays(Vec<Display>),
    Shared(WorkspaceShared),
}

impl Owed {
    /// Whether this makes `older` pointless: the same kind of request about the same thing.
    fn replaces(&self, older: &Owed) -> bool {
        use WorkspaceChange::{
            PutTab, SetFloat, SetFocusedFloat, SetFrame, SetPresentation, ShowTab,
        };
        // Keep closes and reopens in order because the close clears the window's floats.
        match (self, older) {
            (Owed::Focus(_), Owed::Focus(_))
            | (Owed::Displays(_), Owed::Displays(_))
            | (Owed::Shared(_), Owed::Shared(_)) => true,
            (Owed::Change { change: new, .. }, Owed::Change { change: old, .. }) => {
                match (new, old) {
                    (
                        SetFloat { pane: new, change: FloatChange::Bounds(_) },
                        SetFloat { pane: old, change: FloatChange::Bounds(_) },
                    )
                    | (
                        SetFloat { pane: new, change: FloatChange::Minimized(_) },
                        SetFloat { pane: old, change: FloatChange::Minimized(_) },
                    ) => new == old,
                    (ShowTab { window: new, .. }, ShowTab { window: old, .. })
                    | (SetFrame { window: new, .. }, SetFrame { window: old, .. })
                    | (SetPresentation { window: new, .. }, SetPresentation { window: old, .. })
                    | (SetFocusedFloat { window: new, .. }, SetFocusedFloat { window: old, .. }) => {
                        new == old
                    }
                    (PutTab(new), PutTab(old)) => new.id == old.id,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn ask(&self) -> daemon_proto::workspace_request::Ask {
        match self {
            Owed::Change { change, .. } => wire::ask(change),
            Owed::Focus(window) => wire::focus_window(window),
            Owed::Displays(displays) => wire::report_displays(displays),
            Owed::Shared(shared) => wire::put_shared(shared),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Owed::Change { change: WorkspaceChange::AddWindow(_), .. } => "add_window",
            Owed::Change { change: WorkspaceChange::ForgetWindow(_), .. } => "forget_window",
            Owed::Change { change: WorkspaceChange::DropTabs(_), .. } => "drop_tabs",
            Owed::Change { change: WorkspaceChange::ClaimTabs { .. }, .. } => "claim_tabs",
            Owed::Change { change: WorkspaceChange::MoveTab { .. }, .. } => "move_tab",
            Owed::Change { change: WorkspaceChange::PutTab(_), .. } => "put_tab",
            Owed::Change { change: WorkspaceChange::ShowTab { .. }, .. } => "show_tab",
            Owed::Change { change: WorkspaceChange::SetFrame { .. }, .. } => "set_frame",
            Owed::Change { change: WorkspaceChange::SetPresentation { .. }, .. } => {
                "set_presentation"
            }
            Owed::Change { change: WorkspaceChange::SetOpen { .. }, .. } => "set_open",
            Owed::Change { change: WorkspaceChange::PutFloat { .. }, .. } => "put_float",
            Owed::Change { change: WorkspaceChange::SetFloat { .. }, .. } => "set_float",
            Owed::Change { change: WorkspaceChange::DropFloat { .. }, .. } => "drop_float",
            Owed::Change { change: WorkspaceChange::SetFocusedFloat { .. }, .. } => {
                "set_focused_float"
            }
            Owed::Focus(_) => "focus_window",
            Owed::Displays(_) => "report_displays",
            Owed::Shared(_) => "put_shared",
        }
    }
}

/// The requests owed, and the worker sending them.
///
/// Its lock is a leaf: nothing is called while it is held, so it may be taken under `SESSION`.
#[derive(Debug, Default)]
struct Queue {
    state: Mutex<Queued>,
    moved: Condvar,
}

#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools, reason = "independent facts about the worker")]
struct Queued {
    /// Each request, and for one that waits to settle, when it may be sent.
    owed: VecDeque<(Owed, Option<Instant>)>,
    /// A request is with the daemon and not answered.
    in_flight: bool,
    /// The daemon's account may differ from the windows', and is to be applied once nothing
    /// is owed.
    settle_wanted: bool,
    /// That account is being applied, which can owe more.
    settling: bool,
    /// A worker thread is running; when false, the next thing owed starts one.
    running: bool,
    /// Quitting: nothing waits to settle any more.
    flushing: bool,
    /// The session ended: nothing more is sent.
    closed: bool,
}

impl Queued {
    fn pending(&self) -> bool {
        self.in_flight || !self.owed.is_empty()
    }

    /// Whether the daemon has yet to take a change made here, other than a frame that is still
    /// moving. A change can be found only by comparing the two accounts, so a comparison due or
    /// under way counts.
    fn behind(&self) -> bool {
        self.in_flight
            || self.settle_wanted
            || self.settling
            || self.owed.iter().any(|(_, due)| due.is_none())
    }
}

/// What the worker does next.
enum Next {
    Send(Box<Owed>),
    Settle,
    Stop,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Queued> {
        poison::lock(&self.state, "workspace-queue")
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.owed.clear();
        self.moved.notify_all();
    }

    /// Owes the daemon a request, in place of any of the same kind about the same thing that
    /// has not been sent.
    fn owe(self: &Arc<Self>, owed: Owed) {
        let due = matches!(owed, Owed::Change { change: WorkspaceChange::SetFrame { .. }, .. })
            .then(|| Instant::now() + frame_settles_after());
        {
            let mut state = self.lock();
            state.owed.retain(|(older, _)| !owed.replaces(older));
            state.owed.push_back((owed, due));
        }
        self.wake();
    }

    /// Has the daemon's account applied once nothing is owed.
    fn settle_later(self: &Arc<Self>) {
        self.lock().settle_wanted = true;
        self.wake();
    }

    fn wake(self: &Arc<Self>) {
        let start = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            !std::mem::replace(&mut state.running, true)
        };
        self.moved.notify_all();
        if !start {
            return;
        }
        let queue = Arc::clone(self);
        let spawned =
            std::thread::Builder::new().name("zeno-workspace".into()).spawn(move || work(&queue));
        if let Err(error) = spawned {
            self.lock().running = false;
            log::warn(
                "workspace.worker_unstarted",
                fields! {
                    "error" => error.to_string(),
                    "impact" => "the workstation's daemon is not told what changed in the \
                                 windows until the next change starts the worker; the windows \
                                 themselves are unaffected",
                    "check" => "how many threads this process has; the system refused one",
                },
            );
        }
    }

    fn next(&self) -> Next {
        let mut state = self.lock();
        if std::mem::take(&mut state.settling) {
            self.moved.notify_all();
        }
        loop {
            if state.closed {
                break;
            }
            let now = Instant::now();
            let flushing = state.flushing;
            let ready =
                state.owed.iter().position(|(_, due)| flushing || due.is_none_or(|due| due <= now));
            if let Some((owed, _)) = ready.and_then(|at| state.owed.remove(at)) {
                state.in_flight = true;
                return Next::Send(Box::new(owed));
            }
            if let Some(earliest) = state.owed.iter().filter_map(|(_, due)| *due).min() {
                let wait = earliest.saturating_duration_since(now);
                state =
                    self.moved.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            if std::mem::take(&mut state.settle_wanted) {
                state.settling = true;
                return Next::Settle;
            }
            break;
        }
        state.running = false;
        self.moved.notify_all();
        Next::Stop
    }

    /// Keeps a request the daemon did not answer, to be the next one sent.
    fn keep(&self, owed: Owed) {
        let mut state = self.lock();
        if !state.closed {
            state.owed.push_front((owed, None));
        }
        state.in_flight = false;
    }

    fn answered(&self) {
        let mut state = self.lock();
        state.in_flight = false;
        state.settle_wanted = true;
        self.moved.notify_all();
    }

    fn stop(&self) {
        self.lock().running = false;
        self.moved.notify_all();
    }

    /// Waits until nothing is owed, the worker has stopped because the daemon is away, or
    /// `within` has passed.
    fn flush(self: &Arc<Self>, within: Duration) {
        self.lock().flushing = true;
        self.wake();
        self.wait_while(Queued::pending, within);
    }

    fn wait_while(&self, waiting: fn(&Queued) -> bool, within: Duration) {
        let until = Instant::now() + within;
        let mut state = self.lock();
        while waiting(&state) && state.running {
            let now = Instant::now();
            if now >= until {
                break;
            }
            state = self
                .moved
                .wait_timeout(state, until - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Whether `queue` is still the session's: a session a test replaced leaves its worker behind.
fn current(session: &Session, queue: &Arc<Queue>) -> bool {
    Arc::ptr_eq(&session.workspace.queue, queue)
}

fn work(queue: &Arc<Queue>) {
    loop {
        match queue.next() {
            Next::Stop => return,
            Next::Settle => settle(queue),
            Next::Send(owed) => match send(queue, &owed) {
                Sent::Answered => queue.answered(),
                Sent::Unanswered { connected: true } => {
                    queue.keep(*owed);
                    std::thread::sleep(AGAIN_AFTER);
                }
                // A reconnect starts the worker again (`heard`).
                Sent::Unanswered { connected: false } => {
                    queue.keep(*owed);
                    queue.stop();
                    return;
                }
            },
        }
    }
}

enum Sent {
    Answered,
    Unanswered { connected: bool },
}

fn send(queue: &Arc<Queue>, owed: &Owed) -> Sent {
    let (pending, base_rev, sizes_sent) = {
        let session = poison::lock(&SESSION, "session");
        if !current(&session, queue) {
            return Sent::Unanswered { connected: false };
        }
        // What the windows share replaces what the daemon holds, a size set there included. It
        // is sent against the workspace the sizes were merged with, and merged again when that
        // one has moved on.
        let (base_rev, ask, sizes_sent) = match (owed, &session.workspace.confirmed) {
            (Owed::Shared(shared), Some(confirmed)) => {
                let font_sizes = session.workspace.merged_sizes(&session.font_sizes);
                let shared = WorkspaceShared { font_sizes, ..shared.clone() };
                let ours = session.font_sizes.clone();
                (Some(confirmed.rev), wire::put_shared(&shared), Some(ours))
            }
            _ => (None, owed.ask(), None),
        };
        let request = daemon_proto::WorkspaceRequest { base_rev, ask: Some(ask) };
        let backend =
            session.workspace.daemon.as_ref().and_then(|daemon| session.backends.get(daemon));
        let pending = backend.and_then(|backend| backend.follower.workspace(request));
        (pending, base_rev, sizes_sent)
    };
    let answer = pending.and_then(|pending| pending.wait(patience(ANSWER_WITHIN)).ok());
    let mut session = poison::lock(&SESSION, "session");
    if !current(&session, queue) {
        return Sent::Unanswered { connected: false };
    }
    let Some(answer) = answer else {
        let connected = session
            .workspace
            .daemon
            .as_ref()
            .and_then(|daemon| session.backends.get(daemon))
            .is_some_and(|backend| {
                poison::lock(&backend.mirror, "mirror").health() == Health::Connected
            });
        return Sent::Unanswered { connected };
    };
    let (sent, refused_event) = take_answer(&mut session, owed, base_rev, sizes_sent, answer);
    drop(session);
    if let Some(event) = refused_event {
        ffi::emit(&event);
    }
    sent
}

/// Takes the daemon's answer to `owed`, and says what to tell the shell of a refusal once the
/// session's lock is let go.
fn take_answer(
    session: &mut Session,
    owed: &Owed,
    base_rev: Option<u64>,
    sizes_sent: Option<FontSizes>,
    answer: daemon_proto::Answer,
) -> (Sent, Option<Event>) {
    let taken = matches!(
        daemon_proto::Outcome::try_from(answer.outcome),
        Ok(daemon_proto::Outcome::Done | daemon_proto::Outcome::AlreadySo)
    );
    if !taken && answer.reason == HANDING_OVER {
        // Refused without being judged, and with no workspace: the daemon taking over is the
        // one to ask. Dropping the request would undo the change at the next settle.
        return (Sent::Unanswered { connected: true }, None);
    }
    let said = match answer.detail {
        Some(daemon_proto::answer::Detail::Workspace(snapshot)) => Some(wire::read(snapshot)),
        _ => None,
    };
    let moved_on =
        !taken && base_rev.is_some_and(|base| said.as_ref().is_some_and(|said| said.rev != base));
    let mut refused_event = None;
    if !taken && !moved_on {
        log::warn(
            "workspace.refused",
            fields! {
                "request" => owed.kind(),
                "detail" => answer.reason.clone(),
                "impact" => "the change stays out of the daemon's workspace, and the window \
                             goes back to what the daemon holds once nothing else is on its way",
                "check" => "a refusal naming a tab or a window that is not there is ordinary \
                            when something closed or moved it first; any other is a disagreement \
                            between this window and the daemon, and the daemon's log has its side",
            },
        );
        if let Owed::Change {
            change: WorkspaceChange::MoveTab { window, .. },
            notify_refusal: true,
        } = owed
            && session.workspace.refusal_notified.insert(window.clone())
        {
            refused_event = Some(
                Event::new(event::Payload::WorkspaceChangeRefused(WorkspaceChangeRefused {
                    request: owed.kind().to_string(),
                    reason: answer.reason.clone(),
                }))
                .for_window(window.as_str()),
            );
        }
        session.workspace.queue.settle_later();
    }
    if taken
        && let Owed::Change { change: WorkspaceChange::ForgetWindow(name), .. } = owed
        && session.holding.holders().window(name).is_none()
    {
        // Whatever the answer's revision: a later workspace, heard first, may hold a new window
        // of this name, and then `free_forgotten_names` cannot tell it from the forgotten one.
        session.workspace.known.remove(name);
    }
    if taken && let Some(sizes) = sizes_sent {
        // So that a pane put back to its old size while this was on its way reads as sized since.
        session.workspace.sizes_agreed = sizes;
    }
    if let Some(workspace) = said {
        let sync = &mut session.workspace;
        // An event later than this answer may have been taken first, on the reader's thread.
        if sync.confirmed.as_ref().is_none_or(|confirmed| workspace.rev >= confirmed.rev) {
            sync.confirmed = Some(workspace);
            free_forgotten_names(session);
        }
    }
    let sent = if moved_on { Sent::Unanswered { connected: true } } else { Sent::Answered };
    (sent, refused_event)
}

/// Takes what `daemon` now says of the workspace: at each of its bootstraps, and at each
/// change it reports.
///
/// `connected` is a bootstrap, whose workspace is the daemon's account whatever its revision:
/// a daemon started again may count from an older file.
pub(super) fn heard(daemon: &DaemonId, connected: bool) {
    let mut session = poison::lock(&SESSION, "session");
    let Some(backend) = session.backends.get(daemon) else { return };
    let local = backend.remote_host.is_none();
    let said = poison::lock(&backend.mirror, "mirror")
        .workspace()
        .filter(|_| backend.follower.speaks_workspaces())
        .cloned();
    // A Zeno with no record of holders lets its windows share every tab. The workspace puts
    // each tab in one window, so following it would take tabs out of windows that show them.
    let exclusive = session.holding.keeps_record();
    let session = &mut *session;
    let sync = &mut session.workspace;
    if sync.daemon.is_none() && local && exclusive && said.is_some() {
        sync.daemon = Some(daemon.clone());
        log::info("workspace.attached", fields! { "daemon" => daemon.to_string() });
    }
    if connected {
        // A daemon that connects again may have lost what it was asked.
        let workstation = sync.daemon.as_ref() == Some(daemon);
        sync.floats_asked.retain(|pane, _| !workstation && &pane.daemon != daemon);
    }
    if sync.daemon.as_ref() != Some(daemon) {
        // Another machine answering may be what a tab the daemon lists was waiting for.
        if connected && sync.active() {
            sync.queue.settle_later();
        }
        return;
    }
    let Some(said) = said else { return };
    let first = !sync.active();
    if first || connected || sync.confirmed.as_ref().is_some_and(|held| said.rev >= held.rev) {
        if first {
            sync.mirrored.clone_from(&said.windows);
            if !said.windows.is_empty() {
                sync.sizes_agreed.clone_from(&session.font_sizes);
            }
        } else if sync.confirmed.as_ref().is_some_and(|held| said.rev < held.rev) {
            // A daemon that lost its latest state is told every size again.
            sync.sizes_agreed = FontSizes::default();
        }
        sync.confirmed = Some(said);
        free_forgotten_names(session);
    }
    let sync = &mut session.workspace;
    if connected {
        // A daemon started again may have lost both.
        sync.shared_sent = None;
    }
    // A new daemon connects before it has a workspace to give, so its first account counts too.
    if (connected || first) && !sync.displays.is_empty() {
        sync.queue.owe(Owed::Displays(sync.displays.clone()));
    }
    sync.queue.settle_later();
}

/// Remembers an open window as its arrangement has it.
pub(super) fn note(session: &mut Session, window: WindowId, saved: &Saved) {
    if !session.workspace.active() {
        return;
    }
    let held = &session.windows[window];
    let mut record = WorkspaceWindow::of(
        held.name.clone(),
        saved,
        held.placed.frame,
        held.placed.display_id.clone(),
        session
            .workspace
            .closing
            .get(&held.name)
            .and_then(|name| {
                session.workspace.confirmed.as_ref()?.window(name).map(|window| window.open)
            })
            .unwrap_or(true),
    );
    if let Some(last) = session.workspace.mirrored.iter().find(|last| last.name == held.name) {
        held.composition.keep_missing(&mut record, last);
    }
    record.floating.clone_from(&held.floating);
    record.focused_float = held.float_with_keyboard().cloned();
    let part = WorkspaceShared {
        daemons: saved.daemons.clone(),
        font_sizes: session.font_sizes.clone(),
        removed: saved.removed.clone(),
        departed_parts: saved.departed_parts.clone(),
    };
    let name = held.name.clone();
    session.workspace.parts.insert(name.clone(), part);
    session.workspace.records.insert(name, record);
}

/// Remembers an open window's chrome and where it sits, leaving its tabs as they were last
/// noted: for a change that moved no tab, saved before the windows are next published.
pub(super) fn note_chrome(session: &mut Session, window: WindowId, presentation: &Presentation) {
    let held = &session.windows[window];
    let (frame, display_id) = (held.placed.frame, held.placed.display_id.clone());
    let floating = held.floating.clone();
    let focused_float = held.float_with_keyboard().cloned();
    if let Some(record) = session.workspace.records.get_mut(&held.name) {
        record.presentation = Presentation { frame, ..presentation.clone() };
        record.display_id = display_id;
        record.floating = floating;
        record.focused_float = focused_float;
    }
}

/// Says a window here closed. It keeps its tabs.
pub(super) fn closed(session: &mut Session, window: &WindowName) {
    finish_close(session, window, true);
    session.workspace.adopted.remove(window);
    session.workspace.reopened.remove(window);
    session.workspace.parts.remove(window);
}

pub(super) fn kept_open(session: &mut Session, window: &WindowName) {
    finish_close(session, window, false);
    follow(session);
}

fn finish_close(session: &mut Session, window: &WindowName, closed: bool) {
    use daemon_proto::CoreActionEnding as Ending;

    let sync = &mut session.workspace;
    let followed = sync.closing.remove(window);
    let open = if followed && closed {
        sync.confirmed
            .as_ref()
            .and_then(|state| state.window(window))
            .is_some_and(|window| window.open)
    } else {
        !closed
    };
    if let Some(record) = sync.records.get_mut(window) {
        record.open = open;
        if !open {
            // The daemon drops a closed window's floating panes, and their own daemons hide them.
            record.floating.clear();
            record.focused_float = None;
        }
    }
    if let Some(asked) = sync.close_answers.remove(window) {
        if closed {
            asked.answer(Ending::Ran, String::new(), String::new());
        } else {
            asked.answer(
                Ending::Refused,
                format!("{window} stayed open. A modal sheet may be open."),
                String::new(),
            );
        }
    }
    sync.queue.settle_later();
}

pub(super) fn owner(session: &Session) -> Option<&DaemonId> {
    session.workspace.daemon.as_ref()
}

pub(super) fn owns(session: &Session, daemon: &DaemonId) -> bool {
    owner(session) == Some(daemon)
}

pub(super) fn await_close(session: &mut Session, window: WindowName, asked: CoreActionAsked) {
    session.workspace.close_answers.insert(window, asked);
}

/// Says somebody is opening a window that was closed, rather than a launch bringing back one
/// that was open when Zeno last ended, which the daemon may since have closed.
pub(super) fn reopened(session: &mut Session, window: &WindowName) {
    session.workspace.reopened.insert(window.clone());
}

pub(super) fn opened(session: &Session) {
    if session.workspace.active() {
        session.workspace.queue.settle_later();
    }
}

/// Says a window came to the front. A workspace operation can make several windows key while
/// AppKit activates and rearranges them. Only the intended window finishes that raise.
pub(super) fn focused(session: &mut Session, window: &WindowName, by_workspace: bool) {
    let sync = &mut session.workspace;
    if by_workspace {
        if sync.raising.as_ref() == Some(window)
            && session.windows.values().any(|held| held.name == *window && held.is_open())
        {
            sync.raising = None;
        }
        return;
    }
    if sync.active() {
        sync.raising = None;
        sync.raise_sent = None;
        sync.applied_focus = Some(window.clone());
        sync.queue.owe(Owed::Focus(window.clone()));
    }
}

/// Owes the daemon whatever differs between the windows as noted and what it was last sent.
pub(super) fn follow(session: &mut Session) {
    if session.workspace.taken {
        owe_differences(session, false);
    }
}

fn owe_differences(session: &mut Session, settling: bool) {
    if !session.workspace.active() {
        return;
    }
    let to = account(session);
    let sync = &mut session.workspace;
    let steps = changes(&sync.mirrored, &to);
    if settling {
        if !steps.is_empty() && steps == sync.unsettled {
            log::warn(
                "workspace.unsettled",
                fields! {
                    "steps" => steps.len().to_string(),
                    "impact" => "this window and the workstation's daemon disagree about the \
                                 windows and stay that way until something changes here; a \
                                 plugin or a script reading the workspace sees the daemon's side",
                    "check" => "the daemon's log for the requests it refused or changed. The \
                                same corrections were sent twice and the daemon's account came \
                                back the same, which is a bug in one of the two",
                },
            );
            sync.mirrored = to;
            return;
        }
        sync.unsettled.clone_from(&steps);
    }
    for step in steps {
        sync.queue.owe(Owed::Change { change: step, notify_refusal: !settling });
    }
    sync.mirrored = to;

    // With no window open there is nothing to say what the windows share, and an empty answer
    // would have the daemon forget what they call it.
    if sync.parts.is_empty() {
        return;
    }
    let shared = shared(sync, &session.font_sizes);
    if sync.shared_sent.as_ref() != Some(&shared) {
        sync.queue.owe(Owed::Shared(shared.clone()));
        sync.shared_sent = Some(shared);
    }
}

/// What the open windows share, each part once.
fn shared(sync: &Sync, font_sizes: &FontSizes) -> WorkspaceShared {
    let mut shared =
        WorkspaceShared { font_sizes: font_sizes.clone(), ..WorkspaceShared::default() };
    let configured = poison::lock(&APPLIED_DAEMONS, "applied-daemons");
    let ssh = || configured.iter().filter(|daemon| matches!(daemon.endpoint, Endpoint::Ssh { .. }));
    // Publish the new name in the same update that drops the old one, even if the new connection
    // has yet to answer. An update with both names would look like adding a second alias.
    let window_daemons = sync.parts.values().flat_map(|part| &part.daemons).filter(|held| {
        configured.iter().any(|daemon| daemon.id == held.id)
            || ssh().all(|daemon| daemon.endpoint != held.endpoint)
    });
    // An SSH name reused for a local daemon is still in use while that daemon connects.
    let previously_listed =
        sync.shared_sent.iter().chain(sync.confirmed.iter().map(|it| &it.shared));
    let reused_by_local = previously_listed.flat_map(|part| &part.daemons).filter(|old| {
        matches!(old.endpoint, Endpoint::Ssh { .. })
            && configured.iter().any(|daemon| {
                daemon.id == old.id && matches!(daemon.endpoint, Endpoint::Local { .. })
            })
    });
    for daemon in window_daemons.chain(reused_by_local).chain(ssh()) {
        if shared.daemons.iter().all(|kept| kept.id != daemon.id) {
            let current = ssh().find(|configured| configured.id == daemon.id).unwrap_or(daemon);
            shared.daemons.push(current.clone());
        }
    }
    for part in sync.parts.values() {
        shared.removed.extend(part.removed.iter().cloned());
        shared.departed_parts.extend(part.departed_parts.iter().cloned());
    }
    shared.removed.sort();
    shared.removed.dedup();
    shared.departed_parts.sort();
    shared.departed_parts.dedup();
    shared
}

/// Every window as it is here, each tab in one window.
fn account(session: &mut Session) -> Vec<WorkspaceWindow> {
    let open: BTreeSet<WindowName> = session
        .windows
        .values()
        .filter(|window| window.is_open())
        .map(|window| window.name.clone())
        .collect();
    let holders = session.holding.holders();
    let sync = &mut session.workspace;
    let confirmed = sync.confirmed.as_ref();

    let mut to: Vec<WorkspaceWindow> = Vec::new();
    let mut waiting = false;
    for (name, record) in &sync.records {
        let said = confirmed.and_then(|confirmed| confirmed.window(name));
        if open.contains(name) && said.is_some() && !sync.adopted.contains(name) {
            // Opened since the last settle: what the daemon holds for it is applied first.
            waiting = true;
            let mut held = sync.mirrored.iter().find(|mirrored| &mirrored.name == name).cloned();
            if let Some(held) = &mut held
                && sync.reopened.contains(name)
            {
                held.open = true;
            }
            to.extend(held);
        } else {
            if open.contains(name) && said.is_none() {
                // A window the daemon first hears of from here has nothing there to take.
                // Without this, the daemon's echo of it would be applied over whatever the
                // window has done since it was sent.
                sync.adopted.insert(name.clone());
            }
            to.push(record.clone());
        }
    }
    if waiting {
        sync.queue.settle_later();
    }

    // A tab that left every open window for one that is not open here, which has no
    // arrangement being saved to say so.
    let listed: BTreeSet<TabId> =
        to.iter().flat_map(|window| &window.tabs).map(|tab| tab.id.clone()).collect();
    for tab in sync.mirrored.iter().flat_map(|window| &window.tabs) {
        if listed.contains(&tab.id) {
            continue;
        }
        let Some(holder) = holders.holder(&tab.id).filter(|holder| !open.contains(*holder)) else {
            continue;
        };
        if let Some(window) = to.iter_mut().find(|window| &window.name == holder) {
            window.tabs.push(tab.clone());
        }
    }

    // A tab two records list stays with an open window, and of two with the one the record of
    // holders names.
    let mut keeper: BTreeMap<TabId, WindowName> = BTreeMap::new();
    for window in &to {
        for tab in &window.tabs {
            let better = match keeper.get(&tab.id) {
                None => true,
                Some(kept) => {
                    let kept_open = open.contains(kept);
                    let this_open = open.contains(&window.name);
                    (this_open && !kept_open)
                        || (this_open == kept_open && holders.holder(&tab.id) == Some(&window.name))
                }
            };
            if better {
                keeper.insert(tab.id.clone(), window.name.clone());
            }
        }
    }
    for window in &mut to {
        window.tabs.retain(|tab| keeper.get(&tab.id) == Some(&window.name));
        if window.showing.as_ref().is_some_and(|showing| !window.holds_tab(showing)) {
            window.showing = window.tabs.first().map(|tab| tab.id.clone());
        }
    }
    to
}

trait HoldsTab {
    fn holds_tab(&self, tab: &TabId) -> bool;
}

impl HoldsTab for WorkspaceWindow {
    fn holds_tab(&self, tab: &TabId) -> bool {
        self.tabs.iter().any(|held| &held.id == tab)
    }
}

/// Applies the daemon's account to the windows, if nothing is owed to it.
///
/// In two steps with the session's lock let go between them, because a tab a window newly
/// holds has no region until the daemons are reconciled, and a reconcile takes the lock itself.
/// A change a person makes in the gap is owed to the daemon, and the second step then leaves
/// the windows alone until that is answered.
fn settle(queue: &Arc<Queue>) {
    let idle = |session: &Session| {
        current(session, queue)
            && !session.quitting
            && session.workspace.active()
            && !queue.lock().pending()
    };
    let moved = {
        let mut session = poison::lock(&SESSION, "session");
        if !idle(&session) || owes_unsaved(&mut session, queue) {
            return;
        }
        adopt_windows(&mut session);
        give_tabs(&mut session)
    };
    if moved {
        reconcile_every_daemon();
    }
    let (mut changed, events, asks) = {
        let mut session = poison::lock(&SESSION, "session");
        if !idle(&session) || (!moved && owes_unsaved(&mut session, queue)) {
            // Asked for again by the answer to whatever is now owed.
            return;
        }
        let (changed, events) = arrange(&mut session);
        session.workspace.refusal_notified.clear();
        take_account(&mut session);
        forget_emptied(&mut session);
        let sized = take_font_sizes(&mut session);
        owe_differences(&mut session, true);
        let asks = window_floats::settle(&mut session);
        (changed || sized, events, asks)
    };
    window_floats::ask(asks);
    changed |= moved;
    if changed {
        log::info("workspace.applied", fields! { "events" => events.len().to_string() });
        publish("workspace");
    }
    for event in &events {
        ffi::emit(event);
    }
}

/// Gives each pane the text size the daemon holds for it, unless it was sized here since, and
/// says whether any changed.
fn take_font_sizes(session: &mut Session) -> bool {
    let sync = &mut session.workspace;
    let merged = sync.merged_sizes(&session.font_sizes);
    let Some(confirmed) = &sync.confirmed else { return false };
    sync.sizes_agreed.clone_from(&confirmed.shared.font_sizes);
    if let Some(sent) = &mut sync.shared_sent {
        sent.font_sizes.clone_from(&confirmed.shared.font_sizes);
    }
    let changed = merged != session.font_sizes;
    session.font_sizes = merged;
    changed
}

/// Owes the daemon whatever the windows hold that has not been saved yet, and says whether
/// anything is now owed.
///
/// A window changes when a person acts and is saved a moment later, at the next publish. In
/// between it differs from the daemon's account by a change the daemon was never sent, and
/// applying that account would undo it: the tab somebody just opened would be switched away
/// from. Sent first, the change is answered before the account is applied.
fn owes_unsaved(session: &mut Session, queue: &Arc<Queue>) -> bool {
    if !session.workspace.taken {
        return false;
    }
    // A tab moved between two windows has a region in neither until the daemons are
    // reconciled, and noted in that moment it would read as a tab no window holds.
    let daemons: Vec<DaemonId> = session.backends.keys().cloned().collect();
    for daemon in &daemons {
        session.reconcile(daemon);
    }
    for id in session.windows.opened() {
        let saved = publish::arrangement_of(session, id);
        note(session, id, &saved);
    }
    owe_differences(session, false);
    queue.lock().pending()
}

/// Enters each window the daemon holds and the record of holders has never known in that
/// record, closed, with an arrangement written from the daemon's account, so that it can be
/// opened here as any closed window can. [`arrange`] asks for it when the daemon has it open.
///
/// A window named after a process is left out: it remembered nothing, and its process is gone.
fn adopt_windows(session: &mut Session) {
    let Some(confirmed) = session.workspace.confirmed.clone() else { return };
    for said in &confirmed.windows {
        if session.workspace.known.contains(&said.name)
            || session.holding.holders().window(&said.name).is_some()
        {
            continue;
        }
        let Some(arrangement) = session.holding.adopt(&said.name) else { continue };
        let saved = Saved {
            tabs: said.tabs.clone(),
            showing: said.showing.clone(),
            // Its frame stays the daemon's to say: the file's is in the platform's coordinates.
            presentation: Presentation { frame: None, ..said.presentation.clone() },
            ..Saved::default()
        };
        let written = publish::start_arrangement(&arrangement, &saved);
        log::info(
            "workspace.window_adopted",
            fields! {
                "window" => said.name.to_string(),
                "open" => said.open.to_string(),
                "written" => written.to_string(),
            },
        );
    }
}

/// Gives each tab to the window the daemon says holds it, and says whether any moved.
///
/// A tab the daemon gives to a window the record of holders does not know stays where it is:
/// that is a window this process could not take into the record, so nothing here could show it
/// and the tab would be out of reach. The windows' own account of it is then sent back to the
/// daemon.
fn give_tabs(session: &mut Session) -> bool {
    let Some(confirmed) = session.workspace.confirmed.clone() else { return false };
    let mut moved = false;
    for said in &confirmed.windows {
        let open_here =
            session.windows.values().any(|window| window.name == said.name && window.is_open());
        if !open_here && session.holding.holders().window(&said.name).is_none() {
            continue;
        }
        for tab in &said.tabs {
            let held_elsewhere = session.windows.values().any(|window| {
                window.is_open() && window.name != said.name && window.composition.holds(&tab.id)
            });
            let held_there = session.windows.values().any(|window| {
                window.is_open() && window.name == said.name && window.composition.holds(&tab.id)
            });
            let recorded = session.holding.holders().holder(&tab.id) == Some(&said.name);
            let in_place = recorded && !held_elsewhere && (held_there || !open_here);
            if in_place {
                continue;
            }
            session.holding.give(&tab.id, &said.name);
            for window in session.windows.values_mut() {
                if window.name == said.name && window.is_open() {
                    window.composition.hold(tab.id.clone());
                } else {
                    window.composition.let_go(&tab.id);
                }
            }
            moved = true;
        }
    }
    moved
}

/// Brings each open window's order, tabs, chrome and frame to what the daemon says, and asks
/// for a window the daemon has open and this process does not. Answers whether a window's view
/// changed, and what to tell the shell once the session's lock is let go.
fn arrange(session: &mut Session) -> (bool, Vec<Event>) {
    let Some(confirmed) = session.workspace.confirmed.clone() else { return (false, Vec::new()) };
    let mut changed = false;
    let mut events = Vec::new();
    for id in session.windows.opened() {
        let name = session.windows[id].name.clone();
        let Some(said) = confirmed.window(&name) else { continue };
        let local = publish::arrangement_of(session, id);
        let displays = session.workspace.displays.clone();
        let window = &mut session.windows[id];

        let before = shape(&window.composition);
        window.composition.arrange_like(&Saved { tabs: said.tabs.clone(), ..Saved::default() });
        changed |= shape(&window.composition) != before;
        for tab in &said.tabs {
            let had = local.tabs.iter().find(|had| had.id == tab.id);
            changed |= put_tab(&mut window.composition, had, tab);
        }
        // The one place a daemon's account moves what a window shows: a tab that joined or
        // left, a new order, a frame and the chrome all leave the keyboard where it is.
        let showing =
            local.showing.clone().or_else(|| local.tabs.first().map(|tab| tab.id.clone()));
        if let Some(tab) = &said.showing
            && showing.as_ref() != Some(tab)
        {
            changed |= window.composition.show(tab);
        }

        if window.floating != said.floating {
            window.floating.clone_from(&said.floating);
            changed = true;
        }
        if window.float_keyboard != said.focused_float {
            window.float_keyboard.clone_from(&said.focused_float);
            changed = true;
        }

        let chrome = Presentation {
            frame: window.presentation.frame,
            full_screen: said.presentation.full_screen,
            ..said.presentation.clone()
        }
        .with_sidebar_width(said.presentation.sidebar_width);
        // A window the daemon has no frame for keeps the one its shell reported, which is then
        // what the daemon is told.
        let recorded = said.presentation.frame.or(window.placed.frame);
        let moved = recorded != window.placed.frame
            || said.presentation.full_screen != window.presentation.full_screen;
        if chrome != window.presentation {
            window.presentation = chrome;
            events.push(publish::presentation_event(&name, &window.presentation));
        }
        if said.presentation.frame.is_some() {
            window.placed.display_id.clone_from(&said.display_id);
        }
        if moved {
            window.placed.frame = recorded;
            if let Some(frame) = recorded {
                let fitted = placement(frame, &displays);
                events.push(frame_event(&name, fitted, said.presentation.full_screen));
            }
        }
    }

    if !session.quitting {
        window_events(session, &confirmed, &mut events);
    }
    (changed, events)
}

fn window_events(session: &mut Session, confirmed: &Workspace, events: &mut Vec<Event>) {
    for id in session.windows.opened() {
        let name = session.windows[id].name.clone();
        if confirmed.window(&name).is_some_and(|window| !window.open)
            && let Ok(Some(shut)) = lifecycle::closing(session, id, true)
        {
            session.workspace.closing.insert(name);
            events.push(shut);
        }
    }
    let focus = confirmed
        .focused_window
        .as_ref()
        .filter(|name| confirmed.window(name).is_some_and(|window| window.open));
    if session.workspace.applied_focus.as_ref() != focus {
        session.workspace.applied_focus = focus.cloned();
        session.workspace.raising = focus.cloned();
        session.workspace.raise_sent = None;
    }
    for said in confirmed.windows.iter().filter(|said| said.open) {
        let open_here = session.holding.open_here().contains(&said.name);
        // A row with a process is a window this launch is already opening.
        let closed = session
            .holding
            .holders()
            .window(&said.name)
            .is_some_and(|row| row.pid == 0 && row.install == install::INSTALL);
        if !closed || open_here {
            continue;
        }
        let moves = session.keyboard_moves_by_hand;
        let reask = crate::holding::Reask { show: String::new(), by_workspace: true };
        if let Some(reask) = session.holding.ask_to_reopen(&said.name, None, moves, reask) {
            log::info("workspace.window_opened", fields! { "window" => said.name.to_string() });
            events.push(Event::new(event::Payload::ReopenWindow(ReopenWindow {
                name: said.name.to_string(),
                show: reask.show,
                by_workspace: reask.by_workspace,
                ..ReopenWindow::default()
            })));
        }
    }
    if let Some(name) = &session.workspace.raising
        && let Some(window) =
            session.windows.opened().into_iter().find(|&id| session.windows[id].name == *name)
    {
        if session.front == window && session.attention.focused() {
            session.workspace.raising = None;
        } else if session.workspace.raise_sent.as_ref() != Some(name) {
            events.push(
                Event::new(event::Payload::RaiseWindow(RaiseWindow {
                    by_workspace: true,
                    ..RaiseWindow::default()
                }))
                .for_window(name.to_string()),
            );
            session.workspace.raise_sent = Some(name.clone());
        }
    }
}

/// The order of a window's tabs and of each tab's regions.
fn shape(composition: &Composition) -> Vec<(TabId, Vec<DaemonId>)> {
    composition
        .tabs()
        .map(|tab| (tab.id.clone(), tab.regions().map(|region| region.daemon.clone()).collect()))
        .collect()
}

/// Brings one tab's regions to what the daemon says of them: each one's width and pane, and
/// which has the keyboard. The tab is not brought on screen.
#[allow(clippy::float_cmp, reason = "a width either is the one the daemon holds or is not")]
fn put_tab(composition: &mut Composition, had: Option<&SavedTab>, said: &SavedTab) -> bool {
    let mut changed = false;
    for region in &said.regions {
        let Some(id) = composition.region_of(&region.daemon, &said.id) else { continue };
        let had = had.and_then(|tab| tab.regions.iter().find(|had| had.daemon == region.daemon));
        // A tab its daemons keep as one tree has no widths of its own to set.
        if let Some(weight) = region.weight
            && had.is_some_and(|had| had.weight.is_some_and(|held| held != weight))
        {
            composition.set_weight(id, weight);
            changed = true;
        }
        if let Some(pane) = &region.pane
            && had.is_none_or(|had| had.pane.as_ref() != Some(pane))
        {
            composition.set_pane(id, pane.clone());
            changed = true;
        }
        if region.keyboard && !had.is_some_and(|had| had.keyboard) {
            composition.focus_region_in_tab(id);
            changed = true;
        }
    }
    changed
}

/// Takes both accounts afresh once the daemon's has been applied: the open windows as they now
/// are, the others as the daemon has them, and `mirrored` as the daemon's own, so that whatever
/// the windows could not take is sent back as a correction.
fn take_account(session: &mut Session) {
    let Some(confirmed) = session.workspace.confirmed.clone() else { return };
    let opened = session.windows.opened();
    let open: BTreeSet<WindowName> =
        opened.iter().map(|id| session.windows[*id].name.clone()).collect();
    session.workspace.records.retain(|name, _| open.contains(name));
    session.workspace.parts.retain(|name, _| open.contains(name));
    session.workspace.mirrored.clone_from(&confirmed.windows);
    for id in opened {
        let saved = publish::arrangement_of(session, id);
        note(session, id, &saved);
    }
    // A window this process has and has not opened yet is one the daemon may already hold.
    let unopened: Vec<WindowName> = session
        .windows
        .values()
        .filter(|window| !window.is_open())
        .map(|window| window.name.clone())
        .collect();
    for name in unopened {
        if let Some(record) = confirmed.window(&name) {
            session.workspace.records.insert(name, record.clone());
        }
    }
    let rows: Vec<_> = session
        .holding
        .holders()
        .windows()
        .filter(|row| !open.contains(&row.name) && row.install == install::INSTALL)
        .cloned()
        .collect();
    for row in rows {
        if session.workspace.records.contains_key(&row.name) {
            continue;
        }
        let record = confirmed.window(&row.name).cloned().or_else(|| {
            let held: Vec<TabId> = session.holding.holders().held_by(&row.name).cloned().collect();
            from_file(session, &row, &held)
        });
        if let Some(record) = record {
            session.workspace.records.insert(row.name.clone(), record);
        }
    }
    let rows: BTreeSet<WindowName> =
        session.holding.holders().windows().map(|row| row.name.clone()).collect();
    let sync = &mut session.workspace;
    // A window the daemon holds that this process could not take into the record is left as
    // the daemon has it. One the record had and dropped, or one named after a process that is
    // gone, gets no record here and so is forgotten there.
    for said in &confirmed.windows {
        let dropped = sync.known.contains(&said.name) || named_after_a_process(&said.name);
        if !dropped && !rows.contains(&said.name) && !sync.records.contains_key(&said.name) {
            sync.records.insert(said.name.clone(), said.clone());
        }
    }
    sync.taken = true;
    sync.known = rows;
    sync.known.extend(open.iter().cloned());
    sync.reopened.retain(|name| !open.contains(name));
    sync.adopted = open;
}

/// Lets a window the daemon makes have the name of one it has forgotten. The daemon gives out the
/// lowest free name, and one still in `known` would read as dropped here and be forgotten at once.
fn free_forgotten_names(session: &mut Session) {
    let sync = &mut session.workspace;
    let Some(confirmed) = &sync.confirmed else { return };
    let holders = session.holding.holders();
    sync.known.retain(|name| confirmed.window(name).is_some() || holders.window(name).is_some());
}

/// Drops the closed windows that hold nothing any more. [`owe_differences`] then has the daemon
/// forget them too.
fn forget_emptied(session: &mut Session) {
    let emptied = emptied(session);
    if emptied.is_empty() {
        return;
    }
    session.holding.forget(&emptied);
    for name in &emptied {
        session.workspace.records.remove(name);
        log::info("workspace.window_forgotten", fields! { "window" => name.to_string() });
    }
}

/// The closed windows that certainly hold nothing.
///
/// A tab missing from a machine that has not answered, is bringing its tabs back or is stopping
/// may be there yet, so every machine that could hold one has to have said all it holds.
fn emptied(session: &Session) -> Vec<WindowName> {
    let Some(confirmed) = session.workspace.confirmed.as_ref() else { return Vec::new() };
    let mut complete: BTreeSet<&DaemonId> = BTreeSet::new();
    let mut described: BTreeSet<TabId> = BTreeSet::new();
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        described.extend(mirror.tabs().map(|tab| tab.id.clone()));
        if mirror.is_complete() {
            complete.insert(daemon);
        }
    }
    let all_attached = complete.len() == session.backends.len()
        && session.attaching().is_empty()
        && session.followed_or_attaching().len() == session.backends.len();
    let gone = |window: &HeldWindow, tab: &TabId| {
        all_attached
            && !described.contains(tab)
            && window.daemons.iter().all(|daemon| complete.contains(daemon))
    };
    let mut emptied = session.holding.emptied(gone);
    emptied.retain(|name| {
        let row = session.holding.holders().window(name);
        confirmed.window(name).is_none_or(|said| {
            !said.open
                && said.floating.is_empty()
                && row.is_some_and(|row| said.tabs.iter().all(|tab| gone(row, &tab.id)))
                // The row names the machines followed while the window was open, and a tab moved
                // to it since may be on another.
                && said
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.regions)
                    .all(|region| complete.contains(&region.daemon))
        })
    });
    emptied
}

/// Has the closed windows looked at again once nothing is owed, when one of them now holds nothing.
/// Nothing else would: their tabs are in no window here whose change is sent.
pub(super) fn notice_emptied(session: &Session) {
    if session.workspace.taken && !session.quitting && !emptied(session).is_empty() {
        session.workspace.queue.settle_later();
    }
}

/// Imports a window the daemon has yet to see from its arrangement and holder record.
fn from_file(session: &Session, row: &HeldWindow, held: &[TabId]) -> Option<WorkspaceWindow> {
    if row.arrangement.is_empty() {
        return None;
    }
    let mut saved = session.other_arrangement(&row.arrangement).unwrap_or_default();
    saved.tabs.retain(|tab| held.contains(&tab.id));
    for tab in held {
        if saved.tabs.iter().all(|listed| &listed.id != tab) {
            saved.tabs.push(SavedTab { id: tab.clone(), regions: Vec::new() });
        }
    }
    if saved.showing.as_ref().is_some_and(|showing| !held.contains(showing)) {
        saved.showing = None;
    }
    // The shell may still be restoring a window that was open at quit.
    Some(WorkspaceWindow::of(row.name.clone(), &saved, None, None, row.pid != 0))
}

fn frame_event(window: &WindowName, frame: Frame, full_screen: bool) -> Event {
    Event::new(event::Payload::WindowFrameChanged(WindowFrameChanged {
        frame: Some(WindowRect {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: frame.height,
        }),
        full_screen,
    }))
    .for_window(window.as_str())
}

/// Fits windows the OS left off-screen after the display change. Fit the live frame so a
/// saved frame cannot override where the OS already put a window.
pub(crate) fn report_displays(
    displays: Vec<Display>,
    frames: impl Iterator<Item = (String, Frame)>,
) {
    let events = {
        let mut guard = poison::lock(&SESSION, "session");
        let session = &mut *guard;
        let mut events = Vec::new();
        for (name, frame) in frames {
            let Some(id) = session.windows.named(&name) else { continue };
            let window = &session.windows[id];
            if window.is_open() && !window.presentation.full_screen {
                let fitted = placement(frame, &displays);
                if fitted != frame {
                    events.push(frame_event(&window.name, fitted, false));
                }
            }
        }
        if session.workspace.active() {
            session.workspace.queue.owe(Owed::Displays(displays.clone()));
        }
        session.workspace.displays = displays;
        events
    };
    for event in &events {
        ffi::emit(event);
    }
}

/// Waits for the daemon to take what was changed in the windows so far, for a caller about to
/// run something there that reads or changes them. Run ahead of those changes it would see the
/// windows as they were, and a tab switch made before it would take the keyboard back after.
///
/// Returns at once while the daemon is away. Never called with the session locked.
pub(super) fn caught_up() {
    let queue = Arc::clone(&poison::lock(&SESSION, "session").workspace.queue);
    queue.wait_while(Queued::behind, ANSWER_WITHIN);
}

/// Gives the daemon up to a second to take what it is owed, as the app quits.
pub(super) fn flush() {
    let queue = Arc::clone(&poison::lock(&SESSION, "session").workspace.queue);
    queue.flush(QUIT_WAITS);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use zeno_core::composition::Daemon;

    use super::*;

    fn ssh_daemon(id: &str, host: &str) -> Daemon {
        Daemon {
            id: DaemonId::new(id),
            endpoint: Endpoint::Ssh {
                host: host.to_string(),
                options: Vec::new(),
                socket_path: None,
            },
        }
    }

    #[test]
    fn shared_daemons_name_a_renamed_ssh_endpoint_before_it_connects() {
        let _turn = crate::testing::fresh_session();
        let local =
            Daemon { id: DaemonId::new("local"), endpoint: Endpoint::Local { socket_path: None } };
        let before = ssh_daemon("devenv", "work.example");
        let after = Daemon { id: DaemonId::new("work"), ..before.clone() };
        *poison::lock(&APPLIED_DAEMONS, "applied-daemons") = vec![local.clone(), after.clone()];
        let mut sync = Sync::default();
        sync.parts.insert(
            WindowName::new("window-1"),
            WorkspaceShared {
                daemons: vec![local.clone(), before, ssh_daemon("work", "replaced.example")],
                ..WorkspaceShared::default()
            },
        );

        assert_eq!(shared(&sync, &FontSizes::default()).daemons, [local, after]);
    }

    #[test]
    fn shared_daemons_keep_an_ssh_name_reused_by_a_pending_local_daemon() {
        let _turn = crate::testing::fresh_session();
        let before = ssh_daemon("devenv", "work.example");
        let after = Daemon { id: DaemonId::new("work"), ..before.clone() };
        let local =
            Daemon { id: before.id.clone(), endpoint: Endpoint::Local { socket_path: None } };
        *poison::lock(&APPLIED_DAEMONS, "applied-daemons") = vec![local, after.clone()];
        let mut sync = Sync::default();
        sync.confirmed = Some(Workspace {
            shared: WorkspaceShared { daemons: vec![before.clone()], ..WorkspaceShared::default() },
            ..Workspace::default()
        });

        assert_eq!(shared(&sync, &FontSizes::default()).daemons, [before, after]);
    }

    /// The change that made the new window can be heard before the answer to the forgetting.
    #[test]
    fn a_forgotten_windows_name_is_free_when_a_new_window_has_it_before_the_answer() {
        let _turn = crate::testing::fresh_session();
        let mut session = poison::lock(&SESSION, "session");
        let name = WindowName::new("window-2");
        let snapshot = |rev, windows: &[&str]| daemon_proto::WorkspaceSnapshot {
            workspace_rev: rev,
            windows: windows
                .iter()
                .map(|window| daemon_proto::workspace_snapshot::Window {
                    window_id: (*window).to_string(),
                    open: true,
                    ..daemon_proto::workspace_snapshot::Window::default()
                })
                .collect(),
            ..daemon_proto::WorkspaceSnapshot::default()
        };
        session.workspace.known.insert(name.clone());
        session.workspace.confirmed = Some(wire::read(snapshot(8, &["window-2"])));

        let forget = Owed::Change {
            change: WorkspaceChange::ForgetWindow(name.clone()),
            notify_refusal: true,
        };
        let answer = daemon_proto::Answer {
            outcome: daemon_proto::Outcome::Done.into(),
            detail: Some(daemon_proto::answer::Detail::Workspace(snapshot(7, &[]))),
            ..daemon_proto::Answer::default()
        };
        take_answer(&mut session, &forget, None, None, answer);

        assert!(!session.workspace.known.contains(&name), "the new window reads as dropped here");
        assert_eq!(session.workspace.confirmed.as_ref().map(|held| held.rev), Some(8));
    }

    fn show(window: &str, tab: &str) -> Owed {
        Owed::Change {
            change: WorkspaceChange::ShowTab {
                window: WindowName::new(window),
                tab: TabId::new(tab),
            },
            notify_refusal: true,
        }
    }

    fn frame(window: &str, x: f64) -> Owed {
        Owed::Change {
            change: WorkspaceChange::SetFrame {
                window: WindowName::new(window),
                frame: Some(Frame { x, y: 0.0, width: 800.0, height: 600.0 }),
                full_screen: false,
                display_id: None,
            },
            notify_refusal: true,
        }
    }

    /// A queue no worker drains, so what is owed can be read back.
    fn held() -> Arc<Queue> {
        let queue = Arc::new(Queue::default());
        queue.lock().running = true;
        queue
    }

    fn owed(queue: &Queue) -> Vec<Owed> {
        queue.lock().owed.iter().map(|(owed, _)| owed.clone()).collect()
    }

    #[test]
    fn a_newer_request_about_the_same_thing_replaces_one_not_yet_sent() {
        let queue = held();
        queue.owe(show("window-1", "t1"));
        queue.owe(show("window-2", "t7"));
        queue.owe(show("window-1", "t2"));

        assert_eq!(
            owed(&queue),
            vec![show("window-2", "t7"), show("window-1", "t2")],
            "one request per window, the newest, after whatever it may depend on"
        );
    }

    #[test]
    fn a_frame_waits_to_settle_and_other_requests_pass_it() {
        set_frame_settle(Some(Duration::from_mins(1)));
        let queue = held();
        queue.owe(frame("window-1", 10.0));
        queue.owe(frame("window-1", 20.0));
        queue.owe(show("window-1", "t1"));

        assert!(matches!(queue.next(), Next::Send(sent) if *sent == show("window-1", "t1")));
        queue.lock().in_flight = false;
        assert_eq!(owed(&queue), vec![frame("window-1", 20.0)], "a drag is one request");

        queue.lock().flushing = true;
        assert!(
            matches!(queue.next(), Next::Send(sent) if *sent == frame("window-1", 20.0)),
            "quitting sends a frame without waiting for it to settle"
        );
        set_frame_settle(None);
    }

    #[test]
    fn the_daemons_account_is_applied_only_once_nothing_is_owed() {
        let queue = held();
        queue.owe(show("window-1", "t1"));
        queue.lock().settle_wanted = true;

        assert!(matches!(queue.next(), Next::Send(_)));
        assert!(queue.lock().pending(), "a request not answered is still owed");
        queue.answered();
        assert!(matches!(queue.next(), Next::Settle));
        assert!(matches!(queue.next(), Next::Stop));
    }

    /// Applying the daemon's account is also what finds a change made here that was never
    /// owed, such as a window opened while the app was attaching.
    #[test]
    fn the_daemon_is_behind_until_what_applying_its_account_owes_is_answered() {
        let queue = held();
        let behind = || queue.lock().behind();
        queue.owe(show("window-1", "t1"));
        assert!(matches!(queue.next(), Next::Send(_)));
        queue.answered();
        assert!(behind(), "its account is still to be applied");

        assert!(matches!(queue.next(), Next::Settle));
        assert!(behind(), "its account is being applied");
        queue.owe(show("window-1", "t2"));
        assert!(matches!(queue.next(), Next::Send(_)));
        assert!(behind(), "what that owed is not answered");

        queue.answered();
        assert!(matches!(queue.next(), Next::Settle));
        assert!(matches!(queue.next(), Next::Stop));
        assert!(!behind());
    }

    #[test]
    fn a_caller_waiting_on_the_daemon_is_not_held_by_a_frame_still_moving() {
        static WAITING: AtomicBool = AtomicBool::new(false);
        let queue = held();
        {
            let mut state = queue.lock();
            state.settling = true;
            let due = Instant::now() + Duration::from_secs(5);
            state.owed.push_back((frame("window-1", 10.0), Some(due)));
        }
        std::thread::scope(|threads| {
            let caller = threads.spawn(|| {
                let waiting = |state: &Queued| {
                    WAITING.store(true, Ordering::SeqCst);
                    state.behind()
                };
                queue.wait_while(waiting, Duration::from_secs(10));
            });
            while !WAITING.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            threads.spawn(|| queue.next());
            caller.join().expect("the caller waits without panicking");
            let still_owed = owed(&queue);
            queue.close();
            assert_eq!(still_owed, vec![frame("window-1", 10.0)], "it waited for the frame");
        });
    }

    #[test]
    fn a_request_the_daemon_did_not_answer_is_the_next_one_sent() {
        let queue = held();
        queue.owe(show("window-1", "t1"));
        queue.owe(show("window-2", "t2"));
        let Next::Send(first) = queue.next() else { panic!("a request is owed") };
        queue.keep((*first).clone());

        assert!(matches!(queue.next(), Next::Send(again) if again == first));
    }
}
