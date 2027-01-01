mod adopt;
mod batch;
mod conversation;
mod float;
mod layout;
mod reopen;
pub(crate) mod window;
pub(crate) mod wire;

pub(super) use adopt::carry as carry_adopt;
pub(super) use reopen::reopen_and_focus;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

use zeno_core::composition::{DaemonId, FontSizeChange, SavedTab, WindowName};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_daemon_proto::{self as proto, TabPartReply, TabPartRequest, tab_part_request::Request};
use zeno_lua::host::{Guards, Intent, NewPaneType, NewPlacement};
use zeno_lua::workspace::{Change, FontSize};
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::{
    By, Verbs,
    carry::{self, Carried},
    far,
};
use crate::messages::{self, peer::Link};
use crate::session::{self, Reply, Shared, workspace as session_workspace};
use crate::workspace::{NotChanged, Refused, WorkspaceState};

const PART_WAIT: Duration = Duration::from_secs(3);
const QUEUE_CAPACITY: usize = 64;

#[derive(Default)]
pub(super) struct Worker {
    // Layout operations run in order, without holding up pane verbs while a link answers.
    jobs: OnceLock<Option<mpsc::SyncSender<Job>>>,
}

#[derive(Default)]
struct NewPaneWork {
    pane: Option<String>,
    machine: Option<String>,
    run: Option<String>,
    directory: Option<String>,
    env: BTreeMap<String, String>,
    name: Option<String>,
    helper_of: Option<String>,
    hidden: bool,
    quiet: Option<bool>,
    show_in_sidebar: Option<bool>,
    typed: NewPaneType,
    placement: NewPlacement,
    /// Makes a conversation pane, which runs nothing, in place of a terminal.
    conversation: Option<proto::ConversationTarget>,
}

enum Work {
    Change(Box<Change>),
    New(Box<NewPaneWork>),
}

struct Job {
    shared: Weak<Shared>,
    use_id: UseId,
    from: Option<String>,
    work: Work,
    guards: Guards,
    deadline: Instant,
}

impl Worker {
    fn queue(&self, job: Job, verbs: Weak<Verbs>) -> Result<(), Ending> {
        let sender = self.jobs.get_or_init(|| {
            let (sender, jobs) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
            std::thread::Builder::new()
                .name("workspace-verbs".to_string())
                .spawn(move || {
                    for job in jobs {
                        let (Some(verbs), Some(shared)) = (verbs.upgrade(), job.shared.upgrade())
                        else {
                            return;
                        };
                        let ending = job.perform(&verbs, &shared).unwrap_or_else(|ending| ending);
                        verbs.ended(job.use_id, ending);
                    }
                })
                .ok()?;
            Some(sender)
        });
        let sender = sender.as_ref().ok_or_else(|| Ending::refused(Reason::NotReady))?;
        sender.try_send(job).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => Ending::refused(Reason::QueueFull),
            mpsc::TrySendError::Disconnected(_) => Ending::refused(Reason::NotReady),
        })
    }
}

impl Job {
    fn perform(&self, verbs: &Verbs, shared: &Shared) -> Result<Ending, Ending> {
        if shared.lock().workspace().is_none() {
            return Err(refused(Reason::NoWindow, session_workspace::KEEPS_NONE));
        }
        if let Some(name) = &self.from
            && !far::reaches(shared, name)
        {
            return Err(refused(Reason::Unreachable, format!("the link to {name} ended")));
        }
        if crate::clock::machine_now() >= self.deadline {
            return Err(Ending::gave_up(Reason::Late));
        }
        if verbs.frozen.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Ending::gave_up(Reason::Restarted));
        }
        verbs.begin(&self.use_id)?;
        match &self.work {
            Work::Change(change) => match change.as_ref() {
                Change::MsgClose { group, pane } => {
                    validate(change)?;
                    let (group, pane) = (group.as_deref(), pane.as_deref());
                    conversation::close(verbs, shared, &self.use_id, group, pane, self.deadline)
                }
                _ => perform(shared, change, &self.guards, self.deadline),
            },
            Work::New(work) => {
                let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
                if !self.guards.expect.is_empty() || !self.guards.unless.is_empty() {
                    let id = new_pane_guard(shared, &state, work)?.ok_or_else(|| {
                        refused(
                            Reason::Invalid,
                            "the requested workspace target has no pane to guard",
                        )
                    })?;
                    check_guards(shared, &id, &self.guards)?;
                }
                if crate::clock::machine_now() >= self.deadline {
                    return Err(Ending::gave_up(Reason::Late));
                }
                float::new_pane(shared, &state, self.from.as_deref(), work)
            }
        }
    }
}

pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    change: &Change,
    guards: &Guards,
    left_ms: u64,
) -> Carried {
    let job = Job {
        shared: Arc::downgrade(shared),
        use_id: use_id.clone(),
        from: by.from.clone(),
        work: Work::Change(Box::new(change.clone())),
        guards: guards.clone(),
        deadline: crate::clock::machine_now() + Duration::from_millis(left_ms),
    };
    verbs
        .workspace
        .queue(job, Arc::downgrade(verbs))
        .map_or_else(Carried::Ended, |()| Carried::Working)
}

pub(super) fn carry_new(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    left_ms: u64,
) -> Carried {
    let Intent::New {
        pane,
        machine,
        run,
        directory,
        env,
        name,
        helper_of,
        hidden,
        quiet,
        show_in_sidebar,
        typed,
        placement: Some(placement),
        guards,
    } = intent
    else {
        return Carried::Ended(Ending::refused(Reason::Invalid));
    };
    let job = Job {
        shared: Arc::downgrade(shared),
        use_id: use_id.clone(),
        from: by.from.clone(),
        work: Work::New(Box::new(NewPaneWork {
            pane: pane.clone(),
            machine: machine.clone(),
            run: run.clone(),
            directory: directory.clone(),
            env: env.clone(),
            name: name.clone(),
            helper_of: helper_of.clone(),
            hidden: *hidden,
            quiet: *quiet,
            show_in_sidebar: *show_in_sidebar,
            typed: typed.clone(),
            placement: placement.clone(),
            conversation: None,
        })),
        guards: guards.clone(),
        deadline: crate::clock::machine_now() + Duration::from_millis(left_ms),
    };
    verbs
        .workspace
        .queue(job, Arc::downgrade(verbs))
        .map_or_else(Carried::Ended, |()| Carried::Working)
}

fn perform(
    shared: &Shared,
    change: &Change,
    guards: &Guards,
    deadline: Instant,
) -> Result<Ending, Ending> {
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    validate(change)?;
    if let Change::Batch { changes } = change {
        return batch::perform(shared, &state, changes, guards, deadline);
    }
    let pane = change.pane().map(|pane| pane_target(shared, &state, pane)).transpose()?;
    let guarded = !guards.expect.is_empty() || !guards.unless.is_empty();
    // Named here because resolving it takes the session's lock, which `update` holds when the
    // guard is checked again.
    let machine = match change {
        Change::TabNew { machine: Some(machine), .. } if guarded => {
            Some(Owner::id_of(shared, &state, machine))
        }
        _ => None,
    };
    let machine = machine.as_ref();
    let before = guarded.then(|| guard_pane(&state, change, machine)).flatten();
    if guarded {
        let id = change.pane().or(before.as_deref()).ok_or_else(|| {
            refused(Reason::Invalid, "the requested workspace target has no pane to guard")
        })?;
        check_guards(shared, id, guards)?;
    }
    if crate::clock::machine_now() >= deadline {
        return Err(Ending::gave_up(Reason::Late));
    }
    match change {
        Change::WindowNew { .. }
        | Change::WindowClose { .. }
        | Change::WindowForget { .. }
        | Change::WindowFocus { .. }
        | Change::WindowSetFrame { .. }
        | Change::WindowSetSidebar { .. } => {
            let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
            window::perform(shared, &state, change, |state| {
                revalidate_guard(state, change, machine, before.as_deref(), guarded)
            })
        }
        Change::TabFocus { tab } => update(shared, |_, state| {
            revalidate_guard(state, change, machine, before.as_deref(), guarded)?;
            state.focus_tab(&TabId::new(tab), None, now_ms())
        }),
        Change::PaneFocus { pane: id } => {
            let before = pane.expect("pane focus names a pane");
            let pane = if guarded && before.owner.link.is_some() {
                pane_target(shared, &state, id)?
            } else {
                before
            };
            let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
            float::focus_pane(shared, &state, id, &pane)
        }
        Change::MsgOpen { group, hidden, placement } => {
            conversation::open(shared, &state, group, *hidden, placement)
        }
        Change::TabReorder { tab, window, before: anchor, after, index } => {
            update(shared, |_, state| {
                revalidate_guard(state, change, machine, before.as_deref(), guarded)?;
                state.reorder_tab(
                    &TabId::new(tab),
                    window.as_deref().map(WindowName::new).as_ref(),
                    anchor.as_deref().map(TabId::new).as_ref(),
                    after.as_deref().map(TabId::new).as_ref(),
                    *index,
                )
            })
        }
        _ => {
            let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
            revalidate_guard(&state, change, machine, before.as_deref(), guarded)
                .map_err(|why| state_refusal(&why))?;
            layout::perform(shared, &state, change, pane)
        }
    }
}

fn validate(change: &Change) -> Result<(), Ending> {
    fn named(kind: &str, name: &str) -> Result<(), Ending> {
        session::valid_name(kind, name).map_err(|why| refused(Reason::Invalid, why))
    }
    fn optional(kind: &str, name: Option<&String>) -> Result<(), Ending> {
        name.map_or(Ok(()), |id| named(kind, id))
    }
    match change {
        Change::WindowNew { tab, machine } => {
            optional("tab", tab.as_ref())?;
            optional("machine", machine.as_ref())?;
            if tab.is_some() && machine.is_some() {
                return Err(refused(Reason::Invalid, "window.new takes either a tab or a machine"));
            }
        }
        Change::WindowClose { window }
        | Change::WindowForget { window }
        | Change::WindowFocus { window } => {
            named("window", window)?;
        }
        Change::WindowSetFrame { window, display, .. } => {
            named("window", window)?;
            optional("display", display.as_ref())?;
        }
        Change::WindowSetSidebar { window, width_points, .. } => {
            named("window", window)?;
            if width_points.is_some_and(|width| !width.is_finite() || width <= 0.0) {
                return Err(refused(Reason::Invalid, "a sidebar width must be a positive number"));
            }
        }
        Change::Batch { changes } => batch::validate(changes)?,
        Change::MsgOpen { group, hidden, placement } => {
            conversation::validate_open(group, *hidden, placement)?;
        }
        Change::MsgClose { group, pane } => {
            conversation::validate_close(group.as_ref(), pane.as_ref())?;
        }
        Change::TabNew { window, machine, directory, pane, .. } => {
            optional("window", window.as_ref())?;
            optional("machine", machine.as_ref())?;
            optional("pane", pane.as_ref())?;
            if let Some(directory) = directory
                && !Path::new(directory).is_absolute()
            {
                return Err(refused(Reason::Invalid, "the working directory must be absolute"));
            }
        }
        Change::PaneMove { pane, tab, window, split, onto, .. } => {
            named("pane", pane)?;
            optional("tab", tab.as_ref())?;
            optional("window", window.as_ref())?;
            optional("pane", onto.as_ref())?;
            if let Some(split) = split
                && zeno_core::intent::Side::parse(split).is_none()
            {
                return Err(refused(Reason::Invalid, format!("no split side is called {split}")));
            }
            float::validate_pane_move(change)?;
        }
        Change::PaneSetRect { pane, rect } => {
            named("pane", pane)?;
            float::validate_bounds(pane, *rect)?;
        }
        Change::PaneResize { pane, direction, by_fraction, equalize } => {
            named("pane", pane)?;
            layout::validate_resize(direction.as_deref(), *by_fraction, equalize.as_deref())?;
        }
        Change::PaneSetFontSize { pane, size } => {
            named("pane", pane)?;
            if let FontSize::Step(step) = size
                && FontSizeChange::parse(step).is_none()
            {
                let steps = FontSizeChange::READABLE.join(", ");
                return Err(refused(
                    Reason::Invalid,
                    format!("a text size is an offset in points, or one of {steps}"),
                ));
            }
        }
        Change::PaneFocus { pane } => named("pane", pane)?,
        Change::TabReorder { tab, window, before, after, .. } => {
            named("tab", tab)?;
            optional("window", window.as_ref())?;
            optional("tab", before.as_ref())?;
            optional("tab", after.as_ref())?;
        }
        Change::TabZoom { tab, panes } => {
            named("tab", tab)?;
            for pane in panes {
                named("pane", pane)?;
            }
        }
        Change::TabFocus { tab }
        | Change::TabRename { tab, .. }
        | Change::TabColor { tab, .. }
        | Change::TabClose { tab }
        | Change::TabHide { tab }
        | Change::TabUnzoom { tab } => named("tab", tab)?,
    }
    Ok(())
}

fn revalidate_guard(
    state: &WorkspaceState,
    change: &Change,
    machine: Option<&DaemonId>,
    before: Option<&str>,
    guarded: bool,
) -> Result<(), Refused> {
    if guarded && change.pane().is_none() && guard_pane(state, change, machine).as_deref() != before
    {
        return Err(Refused::InvalidPlacement(
            "the guarded pane changed during the request".into(),
        ));
    }
    Ok(())
}

/// The pane a guard on `change` is about. `machine` is the one a new tab was asked for on.
fn guard_pane(
    state: &WorkspaceState,
    change: &Change,
    machine: Option<&DaemonId>,
) -> Option<String> {
    let keyboard = |window: Option<&str>| {
        keyboard_pane(state, &window_named(state, window)?)?.1.map(|pane| pane.to_string())
    };
    let tab = match change {
        Change::TabNew { pane: Some(pane), .. } => return Some(pane.clone()),
        Change::TabNew { window, .. } => {
            let held = window_named(state, window.as_deref())?;
            let (_, pane) =
                new_tab_source(state, &held, machine).or_else(|| keyboard_pane(state, &held))?;
            return pane.map(|pane| pane.to_string());
        }
        Change::WindowNew { tab: None, .. } => return keyboard(None),
        Change::WindowClose { window }
        | Change::WindowForget { window }
        | Change::WindowFocus { window }
        | Change::WindowSetFrame { window, .. }
        | Change::WindowSetSidebar { window, .. } => return keyboard(Some(window)),
        Change::Batch { changes } => return guard_pane(state, changes.first()?, machine),
        Change::WindowNew { tab: Some(tab), .. } => TabId::new(tab),
        _ => TabId::new(change.target()),
    };
    selected_pane(state.tab(&tab)?).map(ToString::to_string)
}

/// The pane a guard on a placed `pane.new` is about: for a split, the pane it splits.
fn new_pane_guard(
    shared: &Shared,
    state: &WorkspaceState,
    work: &NewPaneWork,
) -> Result<Option<String>, Ending> {
    if let Some(parent) = &work.helper_of {
        return Ok(Some(parent.clone()));
    }
    let placement = &work.placement;
    if let Some(beside) = &placement.beside {
        return Ok(Some(beside.clone()));
    }
    if placement.split.is_some() {
        return float::pane_to_split(shared, state, placement).map(|pane| Some(pane.to_string()));
    }
    if let Some(named) = &placement.tab {
        return Ok(match state.tab(&TabId::new(named)) {
            Some(tab) => selected_pane(tab).map(ToString::to_string),
            None => Some(named.clone()),
        });
    }
    Ok(window_named(state, placement.window.as_deref())
        .and_then(|window| keyboard_pane(state, &window)?.1)
        .map(|pane| pane.to_string()))
}

fn window_named(state: &WorkspaceState, named: Option<&str>) -> Option<WindowName> {
    named.map(WindowName::new).or_else(|| state.parts().focused_window.clone())
}

/// A machine with the keyboard, and its pane when the workspace says which.
type KeyboardPlace = (DaemonId, Option<PaneId>);

/// Where the keyboard is in `window`: a float over it before a pane in its tab.
fn keyboard_pane(state: &WorkspaceState, window: &WindowName) -> Option<KeyboardPlace> {
    let record = state.window(window)?;
    record
        .focused_float
        .as_ref()
        .and_then(|pane| record.floating.iter().find(|entry| &entry.pane_id == pane))
        .map(|entry| (entry.daemon.clone(), Some(entry.pane_id.clone())))
        .or_else(|| tab_keyboard_pane(state, window))
}

fn tab_keyboard_pane(state: &WorkspaceState, window: &WindowName) -> Option<KeyboardPlace> {
    let tab = state.tab(state.window(window)?.active_tab.as_ref()?)?;
    let region = tab.regions.iter().find(|region| region.keyboard)?;
    Some((region.daemon.clone(), region.pane.clone()))
}

/// The pane a new tab in `window` takes its machine and directory from when the request names no
/// pane. With `machine`, only a pane there will do.
fn new_tab_source(
    state: &WorkspaceState,
    window: &WindowName,
    machine: Option<&DaemonId>,
) -> Option<KeyboardPlace> {
    let there = |source: &KeyboardPlace| machine.is_none_or(|machine| &source.0 == machine);
    keyboard_pane(state, window)
        .filter(there)
        .or_else(|| tab_keyboard_pane(state, window).filter(there))
}

fn selected_pane(tab: &SavedTab) -> Option<&PaneId> {
    tab.regions.iter().find(|region| region.keyboard)?.pane.as_ref()
}

fn check_guards(shared: &Shared, pane: &str, guards: &Guards) -> Result<(), Ending> {
    if shared.lock().runs(pane) {
        return carry::pane_allows(shared, pane, &guards.expect, &guards.unless)
            .map_err(Ending::guard);
    }
    let machine = shared
        .api
        .linked
        .holding(pane)
        .ok_or_else(|| refused(Reason::NoPane, format!("no linked daemon holds pane {pane}")))?
        .peer
        .name;
    match far::check_guards(shared, &machine, pane, &guards.expect, &guards.unless) {
        far::Checked::Holds => Ok(()),
        far::Checked::Ended(ending) => Err(ending),
        far::Checked::TooOld => {
            Err(refused(Reason::PeerTooOld, format!("{machine} cannot check the guard for {pane}")))
        }
        far::Checked::Unreachable => {
            Err(refused(Reason::Unreachable, format!("{machine} did not answer for pane {pane}")))
        }
    }
}

fn refused(reason: Reason, message: impl Into<String>) -> Ending {
    Ending::refused(reason).with(Detail::Explanation { message: message.into() })
}

fn uncertain(message: impl Into<String>) -> Ending {
    Ending::unknown(Reason::Interrupted).with(Detail::Explanation { message: message.into() })
}

fn now_ms() -> i64 {
    i64::try_from(crate::clock::now_ms()).unwrap_or(i64::MAX)
}

fn update(
    shared: &Shared,
    act: impl FnOnce(&session::Session, &mut WorkspaceState) -> Result<bool, Refused>,
) -> Result<Ending, Ending> {
    match session_workspace::change(shared, act) {
        Ok(true) => Ok(Ending::done()),
        Ok(false) => Ok(Ending::done().again()),
        Err(NotChanged::Refused(why)) => Err(state_refusal(&why)),
        Err(NotChanged::HandingOver) => Err(refused(Reason::Cannot, session::HANDING_OVER)),
        Err(NotChanged::Off(why) | NotChanged::Malformed(why)) => Err(refused(Reason::Cannot, why)),
    }
}

fn state_refusal(why: &Refused) -> Ending {
    let reason = match why {
        Refused::NoSuchPane(_) => Reason::NoPane,
        Refused::NoSuchTab(_) => Reason::NoTab,
        Refused::NoSuchWindow(_) => Reason::NoWindow,
        Refused::LastOpenWindow(_) => Reason::Cannot,
        Refused::UnsupportedPositioning => Reason::Unsupported,
        _ => Reason::Invalid,
    };
    refused(reason, why.to_string())
}

#[derive(Clone)]
struct Owner {
    id: DaemonId,
    link: Option<Arc<Link>>,
}

impl Owner {
    fn local(shared: &Shared, state: &WorkspaceState) -> Self {
        let socket = shared.lock().socket_path().to_string_lossy().into_owned();
        Self { id: state.own_name(&socket), link: None }
    }

    fn remote(shared: &Shared, id: DaemonId) -> Result<Self, Ending> {
        let link = shared
            .peers
            .to(id.as_str())
            .filter(|link| !link.is_closed())
            .ok_or_else(|| refused(Reason::Unreachable, format!("the link to {id} is down")))?;
        if link.speaks.minor < proto::version::OLDEST_LINKED {
            return Err(refused(
                Reason::PeerTooOld,
                format!("{id} is too old to take workspace verbs"),
            ));
        }
        Ok(Self { id, link: Some(link) })
    }

    fn id_of(shared: &Shared, state: &WorkspaceState, name: &str) -> DaemonId {
        let local = Self::local(shared, state).id;
        if name == local.as_str() || name == shared.api.source().daemon {
            return local;
        }
        if let Some(known) = shared.api.linked.machine(name) {
            return DaemonId::new(known.peer.name);
        }
        // What a machine linked to this one calls it, until it has read this one's identity. The
        // person may have given a link the same name.
        let is_linked =
            || shared.peers.to(name).is_some() || shared.api.linked.named(name).is_some();
        if name == shared.peers.us() && !is_linked() { local } else { DaemonId::new(name) }
    }

    fn named(shared: &Shared, state: &WorkspaceState, name: &str) -> Result<Self, Ending> {
        let local = Self::local(shared, state);
        let id = Self::id_of(shared, state, name);
        if id == local.id { Ok(local) } else { Self::remote(shared, id) }
    }

    fn ask(
        &self,
        shared: &Shared,
        request: Request,
        expected: Option<proto::Tab>,
    ) -> Result<TabPartReply, Ending> {
        let writes = !matches!(request, Request::Pane(_) | Request::Tab(_));
        let ask = TabPartRequest { request: Some(request), expected, create_from_pane: None };
        self.send(shared, ask, writes)
    }

    fn send(
        &self,
        shared: &Shared,
        ask: TabPartRequest,
        writes: bool,
    ) -> Result<TabPartReply, Ending> {
        self.send_within(shared, ask, writes, PART_WAIT)
    }

    fn send_within(
        &self,
        shared: &Shared,
        ask: TabPartRequest,
        writes: bool,
        patience: Duration,
    ) -> Result<TabPartReply, Ending> {
        let got = match &self.link {
            None => local_part(shared, ask),
            Some(link) => link.tab_part(ask, patience).ok_or_else(|| {
                let message = format!("{} did not answer the tab part request", self.id);
                if writes { uncertain(message) } else { refused(Reason::Unreachable, message) }
            })?,
        };
        match got.outcome() {
            proto::Outcome::Done | proto::Outcome::AlreadySo => Ok(got),
            proto::Outcome::NotThere => Err(refused(Reason::NoTab, got.reason)),
            proto::Outcome::Unspecified if writes => Err(uncertain(got.reason)),
            _ => {
                let reason = Reason::parse(&got.refused_as).unwrap_or(Reason::Cannot);
                Err(refused(reason, got.reason))
            }
        }
    }
}

struct PaneTarget {
    owner: Owner,
    part: proto::Tab,
    quick_terminal: bool,
    window_float_rev: u64,
}

fn pane_target(shared: &Shared, state: &WorkspaceState, pane: &str) -> Result<PaneTarget, Ending> {
    let local = {
        let session = shared.lock();
        session.pane_tab_record(pane).map(|tab| {
            let quick = session.is_quick_terminal(pane);
            let rev = session.pane_window_float_rev(pane);
            (tab, quick, rev)
        })
    };
    let (owner, part, quick_terminal, window_float_rev) = if let Some((tab, quick, rev)) = local {
        (Owner::local(shared, state), tab, quick, rev)
    } else if let Some(peer) = shared.api.linked.holding(pane) {
        let owner = Owner::remote(shared, DaemonId::new(peer.peer.name))?;
        let reply = owner.ask(shared, Request::Pane(pane.to_string()), None)?;
        let part = reply.tab.ok_or_else(|| refused(Reason::NoPane, format!("no pane {pane}")))?;
        (owner, part, reply.quick_terminal, reply.window_float_rev)
    } else {
        return Err(refused(Reason::NoPane, format!("no live pane {pane}")));
    };
    Ok(PaneTarget { owner, part, quick_terminal, window_float_rev })
}

pub(crate) fn part_for(shared: &Shared, link: &Arc<Link>, ask: TabPartRequest) -> TabPartReply {
    let named_home = messages::human_home_elsewhere(shared);
    if named_home.as_deref() != Some(&link.peer.name) || !shared.peers.has(link) {
        return session_workspace::tab_part_reply(Reply::refused(
            "tab part requests must come over the workstation's live link",
        ));
    }
    local_part(shared, ask)
}

fn local_part(shared: &Shared, mut ask: TabPartRequest) -> TabPartReply {
    if let Some(Request::Reopen(reopen)) = ask.request {
        return reopened_part(shared, reopen);
    }
    let Some(Request::Create(mut create)) =
        ask.request.take_if(|r| matches!(r, Request::Create(_)))
    else {
        return shared.lock().tab_part(ask);
    };
    let mut session = shared.lock();
    if create.directory.is_none()
        && let Some(pane) = ask.create_from_pane
    {
        let Some(held) = session.held(&pane) else {
            return session_workspace::tab_part_reply(Reply::not_there(format!(
                "no pane {pane} on this daemon"
            )));
        };
        create.directory = Some(held.cwd).filter(|cwd| !cwd.is_empty());
        create.directory_inherited = create.directory.is_some();
    }
    let starting = session.preparing(*create);
    drop(session);
    let mut starting = match starting {
        Ok(starting) => starting,
        Err(reply) => return session_workspace::tab_part_reply(reply),
    };
    let started = starting.start();
    let ran = matches!(started, Ok(Some(_)));
    let mut session = shared.lock();
    let reply = session.started(starting, started);
    session.state_changed();
    if ran && reply.outcome != proto::Outcome::Done {
        let mut lost = session_workspace::tab_part_reply(reply);
        lost.outcome = proto::Outcome::Unspecified.into();
        return lost;
    }
    session_workspace::tab_part_reply(reply)
}

/// Reopens a pane closed on this daemon, with its tab shown, for the workstation to focus.
fn reopened_part(shared: &Shared, reopen: proto::pane_request::Reopen) -> TabPartReply {
    let (reply, ran) = session::reopen_here(shared, reopen);
    let Some(proto::answer::Detail::Reopened(reopened)) = reply.detail.as_deref() else {
        let mut lost = session_workspace::tab_part_reply(reply);
        if ran {
            lost.outcome = proto::Outcome::Unspecified.into();
        }
        return lost;
    };
    let mut session = shared.lock();
    session.show_pane(&reopened.pane);
    session.state_changed();
    let (tab, reopened) = (session.pane_tab_record(&reopened.pane), Some(reopened.clone()));
    TabPartReply { tab, reopened, ..session_workspace::tab_part_reply(reply) }
}
