//! Point-in-time `WindowNow` snapshots, terminal grids, machine details, plugin-support warnings,
//! daemon census, and read-only session, daemon, and pane lookups.

use std::collections::BTreeSet;
use std::sync::Arc;

use zeno_core::composition::{DaemonId, Endpoint, View, ViewTree, WindowName, ZenoTab};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::intent::{BackendChannel, Grid, Parent};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::mirror::{Health, Mirror};
use zeno_core::roster::{Numbering, Roster};
use zeno_core::sentence::ended;
use zeno_daemon_client::records;

use crate::proto::MessageGroup as GroupMessage;

use super::patience::patience;
use super::{
    ATTACHES, PaneAgent, SESSION, WindowId, attaching_anything, daemon_records_path, group_message,
    startup,
};

/// The pane a machine's part of a tab is showing, or `None` when that machine has no part of
/// the tab.
///
/// What a pane split onto another machine is put beside once the tab already has a part there.
/// The region's own pane first, because that is the one somebody last had the keyboard in; the
/// mirror's first pane in the tab for a part no reconcile has given a region yet.
pub(crate) fn pane_in_part(window: WindowId, daemon: &DaemonId, tab: &TabId) -> Option<PaneId> {
    let session = poison::lock(&SESSION, "session");
    let shown = session.windows[window]
        .composition
        .region_of(daemon, tab)
        .and_then(|region| session.windows[window].composition.region(region))
        .and_then(|region| region.pane.clone());
    if shown.is_some() {
        return shown;
    }
    let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
    mirror.panes_in_tab(tab).next().map(|pane| pane.id.clone())
}

/// The pane this window's keyboard feeds, named.
pub(crate) fn focused_pane(window: WindowId) -> Option<PaneId> {
    poison::lock(&SESSION, "session").keyboard_key(window).map(|key| key.pane)
}

/// The pane the keyboard is on in the tab this window shows, with its machine: the tab's own
/// pane even while the keyboard is on a pane floating over the window, which is in no tab of
/// it. What a request about "the tab the keyboard is in" means.
pub(crate) fn keyboard_in_tab(window: WindowId) -> Option<(DaemonId, PaneId)> {
    let session = poison::lock(&SESSION, "session");
    let region = session.windows[window].composition.focused_region()?;
    Some((region.daemon.clone(), region.pane.clone()?))
}

/// Which daemon holds the pane Zeno calls this, if any followed one does.
///
/// What lets a caller name a pane and nothing else. A name is unique across every attached
/// machine, so saying which machine holds it would be asking for something the caller has no
/// way to know and no reason to.
pub(crate) fn daemon_holding(pane: &PaneId) -> Option<DaemonId> {
    locate(pane).map(|(daemon, ..)| daemon)
}

/// Why no machine holds a pane somebody named, so `cost`.
pub(crate) fn why_no_pane(pane: &PaneId, cost: &str) -> String {
    poison::lock(&SESSION, "session").why_no_pane(pane, cost)
}

/// A pane as the parent of a new one, named as the agent list names it, or none when no machine
/// holds it. A pane from a daemon before words, which nobody named, goes by its id.
pub(crate) fn parent(pane: &PaneId) -> Option<Parent> {
    let session = poison::lock(&SESSION, "session");
    let (daemon, _) = session.locate(pane)?;
    let mirror = poison::lock(&session.backends.get(&daemon)?.mirror, "mirror");
    let held = mirror.pane(pane)?;
    let name = zeno_core::roster::pane_name(held).unwrap_or(pane.as_str()).to_string();
    Some(Parent { pane: pane.clone(), name })
}

/// The tab a pane is in, on whichever machine holds it.
pub(crate) fn tab_of_pane(pane: &PaneId) -> Option<TabId> {
    locate(pane).map(|(_, tab)| tab)
}

/// This window's name, as the record of which window holds each tab spells it.
pub(crate) fn window_name(window: WindowId) -> String {
    poison::lock(&SESSION, "session").windows[window].name.to_string()
}

/// The daemon this window's keyboard is on.
///
/// What a request naming no daemon means, for the same reason an empty pane id means the
/// focused pane: a menu item is about what is in front of the user and has nothing else to
/// say.
pub(crate) fn focused_daemon(window: WindowId) -> Option<DaemonId> {
    let session = poison::lock(&SESSION, "session");
    if let Some(float) = session.windows[window].float_with_keyboard() {
        return Some(float.daemon.clone());
    }
    session.windows[window].composition.focused_region().map(|region| region.daemon.clone())
}

/// The pane this window's keyboard feeds on one named machine.
///
/// What a request that names a machine and no pane means, in three steps: the pane the keyboard
/// is on if that is on the named machine, then that machine's half of the tab on screen, and
/// failing both that machine's first pane anywhere in the window. So `--daemon` reaches the pane
/// somebody would be typing into if they went there.
///
/// The third step is what a window showing one tab needs. At most one machine's panes are drawn
/// unless somebody has grouped two, so a machine whose tabs are all in the background is the
/// ordinary state rather than a rare one - and refusing there would leave `--daemon` working
/// only for whichever machine happened to be on screen.
///
/// Read from the composition, because the daemon keeps no focus of its own: where this window's
/// requests land is this window's to decide.
pub(crate) fn focused_pane_on(window: WindowId, daemon: &DaemonId) -> Option<PaneId> {
    let session = poison::lock(&SESSION, "session");
    let floating = session.windows[window].float_with_keyboard();
    if let Some(float) = floating.filter(|float| &float.daemon == daemon) {
        return Some(float.pane.clone());
    }
    let on_screen = session.windows[window]
        .composition
        .focused_region()
        .filter(|region| &region.daemon == daemon)
        .or_else(|| {
            session.windows[window].composition.regions().find(|region| &region.daemon == daemon)
        })
        .and_then(|region| region.pane.clone());
    if on_screen.is_some() {
        return on_screen;
    }
    // A machine whose tabs are all in the background, which is now the ordinary state rather
    // than a rare one: a window shows one tab, so at most one machine's panes are drawn unless
    // somebody has grouped two. `--daemon` names a machine directly, and a caller saying it
    // means "act over there" rather than "act over there if it happens to be on screen".
    session.windows[window]
        .composition
        .tabs()
        .flat_map(ZenoTab::regions)
        .find(|region| &region.daemon == daemon)?
        .pane
        .clone()
}

/// Whether this window is holding any tab with panes on this machine.
///
/// Not the same question as whether it is *showing* one: a tab in the background is still a
/// tab this window can act on, and a machine that has none is one nothing in the window can
/// reach.
pub(crate) fn holding_nothing(window: WindowId, daemon: &DaemonId) -> bool {
    let session = poison::lock(&SESSION, "session");
    !session.windows[window]
        .composition
        .tabs()
        .any(|tab| tab.daemons().any(|holding| holding == daemon))
}

/// Whether this window is following a daemon by this name.
///
/// What lets a name somebody typed be refused by name rather than reaching [`submit`], which
/// answers for an unfollowed daemon with a message about a bug in the core.
pub(crate) fn is_following(daemon: &DaemonId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.contains_key(daemon)
}

/// Whether a daemon the config names is still being attached, and not yet followed.
pub(crate) fn is_attaching(daemon: &DaemonId) -> bool {
    !is_following(daemon) && poison::lock(&ATTACHES, "attaches").under_way.contains(daemon)
}

/// Whether the config file names this daemon.
pub(crate) fn is_configured(daemon: &DaemonId) -> bool {
    let configured = poison::lock(&startup::CONFIGURED_DAEMONS, "settings");
    configured.iter().flatten().any(|named| named.id == *daemon)
}

/// Whether a daemon is being attached and has not yet failed to be: one worth waiting for.
fn on_its_first_attempt(daemon: &DaemonId) -> bool {
    is_attaching(daemon) && !poison::lock(&ATTACHES, "attaches").failed_once.contains(daemon)
}

/// Every daemon this window is following, in the order the window shows them.
///
/// For naming the machines there are when somebody has named one there is not. The window's
/// order rather than the config file's, so the list reads the way `zeno window` prints it.
pub(crate) fn attached_daemons(window: WindowId) -> Vec<DaemonId> {
    let session = poison::lock(&SESSION, "session");
    session.windows[window].composition.daemons().map(|daemon| daemon.id.clone()).collect()
}

/// Everything about this window at one moment, for a caller that gets no events.
///
/// The shell is told what changed as it changes and builds its own picture; a script runs for
/// one command and has nothing to build on, so it has to be able to ask. Same builders as
/// [`publish`], so the answer cannot contradict what the window is drawing.
pub(crate) struct WindowNow {
    pub view: View,
    pub arranged_tree: Option<ViewTree>,
    pub roster: Roster,
    /// What the numbered chords name at this moment, so the answer carries the same numbers
    /// the sidebar is drawing rather than leaving a reader to guess them.
    pub numbering: Numbering,
    /// Every pane, with the state the window would paint for it - which is not always the one
    /// the daemon reported: `done` is this window's answer rather than the daemon's, because a
    /// daemon cannot see which window has been looked at.
    pub agents: Vec<PaneAgent>,
    /// Each followed daemon: how much of its truth Zeno has, and enough about it to decide
    /// deliberately what happens to it.
    pub daemons: Vec<Machine>,
    /// This window's name, as the record of which window holds each tab spells it.
    pub name: String,
    /// Every other window, open or closed, with the tabs it holds.
    pub others: Vec<OtherWindow>,
    /// How every tab every window holds is arranged, this window's first, when the caller asked
    /// for the layout. A closed window's are laid out from its record.
    pub layouts: Vec<View>,
    /// How big each pane's terminal is, when the caller asked for the layout.
    pub grids: Vec<(DaemonId, PaneId, Grid)>,
    pub asking: Vec<crate::proto::AskingEntry>,
    pub groups: Vec<GroupMessage>,
    pub quick_terminal: Option<crate::proto::QuickTerminalStatus>,
}

/// Another window, as this one can describe it.
#[derive(Debug)]
pub(crate) struct OtherWindow {
    pub name: String,
    /// Zero once it has closed.
    pub pid: u32,
    /// Its tabs, described from this window's copy of each daemon.
    pub roster: Roster,
}

/// One machine this window is attached to, as anything outside the core reads it.
///
/// Zeno is the only thing that can answer this. A socket can be asked what it holds and the
/// OS can be asked which process holds a socket, and nothing gets from one to the other - so
/// the pairing is Zeno's to keep, because Zeno either started the daemon or chose to
/// attach to it (kan a_28YghIUw2).
#[derive(Debug, Clone)]
pub(crate) struct Machine {
    pub daemon: DaemonId,
    /// Where it runs, or `None` for this machine.
    pub host: Option<String>,
    pub socket_path: String,
    pub started: bool,
    pub health: Health,
    pub detail: String,
    /// Every directory its panes are in, deduplicated and in order.
    ///
    /// What makes a process recognisable at the moment somebody is deciding whether to end it.
    /// A count says how much would be lost; a directory says what.
    pub directories: Vec<String>,
    pub panes: usize,
    /// How long its daemon last took to answer, for one on an SSH machine.
    pub round_trip: Option<std::time::Duration>,
}

/// What a machine's line in `zeno window` says beside its health: why it is not connected, or
/// for a connected one, what its last restart cost.
/// What to tell a person about a daemon that runs no plugins, since it then takes no compaction
/// thresholds from this config and nothing else would say why. `subject` names the daemon.
fn too_old_for_plugins(runs_plugins: Option<bool>, subject: &str) -> Option<String> {
    (runs_plugins == Some(false)).then(|| {
        format!(
            "{subject} is older than Lua plugins, so it is sent no plugins and none of their \
             settings, compaction's thresholds included; it goes on compacting by whatever \
             thresholds it already held. Update Zeno on its machine and restart its daemon, \
             and it runs them."
        )
    })
}

/// A sentence for each followed daemon too old to run plugins, for whoever just reloaded the
/// config file: the plugins and settings it holds reach none of them.
pub(crate) fn daemons_without_plugins() -> Vec<String> {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .values()
        .filter_map(|backend| {
            let description = backend.channel.description();
            let mut subject = description.to_string();
            if let Some(first) = subject.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            too_old_for_plugins(backend.channel.runs_plugins(), &subject)
        })
        .collect()
}

/// `detail` with `more` after it, when there is more.
fn joined(detail: &str, more: Option<String>) -> String {
    match more {
        Some(more) if detail.is_empty() => more,
        Some(more) => format!("{} {more}", ended(detail)),
        None => detail.to_string(),
    }
}

fn machine_detail(mirror: &Mirror) -> String {
    match (mirror.health_detail(), mirror.last_restart()) {
        ("", Some(restart)) => restart.summary(),
        (detail, _) => detail.to_string(),
    }
}

/// How big each pane's terminal is, for a caller describing the layout.
///
/// Asked of each daemon with the session let go, as `read_pane` asks for text: a daemon slow to
/// answer must not hold up the window. One that cannot answer - not connected, or too old to know
/// the question - is left out and logged, and its panes' sizes are then unknown rather than
/// guessed.
fn grids(channels: Vec<(DaemonId, Arc<dyn BackendChannel>)>) -> Vec<(DaemonId, PaneId, Grid)> {
    let mut grids = Vec::new();
    for (daemon, channel) in channels {
        match channel.grids() {
            Ok(found) => {
                grids.extend(found.into_iter().map(|(pane, grid)| (daemon.clone(), pane, grid)));
            }
            Err(refusal) => log::info(
                "window.grids.unread",
                fields! {
                    "daemon" => daemon.to_string(),
                    "detail" => refusal.to_string(),
                    "impact" => "the layout says this daemon's panes' sizes are unknown",
                },
            ),
        }
    }
    grids
}

/// Everything about a window at one moment, read under one lock so its layout cannot describe a
/// tab its roster has already lost.
pub(crate) fn window(window: WindowId, layout: bool) -> WindowNow {
    let session = poison::lock(&SESSION, "session");
    // No reconcile, unlike `publish`. This is a read: a caller asking what the window shows
    // must not be able to move the keyboard or open a region by asking, and anything that
    // needed reconciling has already published.
    // Text combines helpers across windows, so they need ranks from the same mirror snapshot.
    let (view, roster, others, arranged_tree, quick_terminal) = {
        let mirrors = session.mirrors();
        let view = session.view_with(window, &mirrors);
        let roster = session.roster_with(window, &view, &mirrors);
        let arranged_tree =
            view.tab.as_ref().filter(|_| !layout && !view.zoomed_panes.is_empty()).and_then(
                |tab| session.arranged_with(window, tab, &mirrors, &session.attaching())?.tree,
            );
        let quick_terminal =
            session.quick_terminal_status(|id| mirrors.get(id).map(|held| &**held));
        (view, roster, session.other_windows(window, &mirrors), arranged_tree, quick_terminal)
    };
    let numbering = session.numbering(window, &roster);

    let agents = session.agents();
    let mut daemons = Vec::new();
    for (id, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        let mut directories: Vec<String> = Vec::new();
        let mut panes = 0usize;
        for pane in mirror.panes() {
            panes += 1;
            if !pane.cwd.is_empty() && !directories.contains(&pane.cwd) {
                directories.push(pane.cwd.clone());
            }
        }
        daemons.push(Machine {
            daemon: id.clone(),
            host: backend.remote_host.clone(),
            socket_path: backend.socket_path.clone(),
            started: backend.started,
            health: mirror.health(),
            detail: joined(
                &machine_detail(&mirror),
                too_old_for_plugins(backend.channel.runs_plugins(), "Its daemon"),
            ),
            directories,
            panes,
            round_trip: backend.latency.last(),
        });
    }

    let name = session.windows[window].name.to_string();
    let open_here = session.holding.open_here();
    let (layouts, channels) = if layout {
        let channels: Vec<(DaemonId, Arc<dyn BackendChannel>)> = session
            .backends
            .keys()
            .filter_map(|daemon| Some((daemon.clone(), session.channel_of(daemon)?)))
            .collect();
        // Every window's tabs, not only this one's: `panes` lists every pane wherever it is,
        // and a pane in another window has a frame in its own tab as much as one here does. A
        // closed window is laid out from its record, as it would be if it reopened.
        let mut layouts = session.arranged(window);
        for (other, held) in session.windows.iter() {
            if other != window && held.is_open() {
                layouts.extend(session.arranged(other));
            }
        }
        let open: BTreeSet<&WindowName> = session
            .windows
            .iter()
            .filter(|(_, held)| held.is_open())
            .map(|(_, held)| &held.name)
            .collect();
        for held in session.holding.holders().windows() {
            if held.name != session.windows[window].name && !open.contains(&held.name) {
                layouts.extend(session.arranged_closed(held, window));
            }
        }
        (layouts, channels)
    } else {
        (Vec::new(), Vec::new())
    };
    let asking = session.asking_entries(&agents);
    let groups = session.groups_sent.clone().into_iter().map(group_message).collect();
    drop(session);
    let grids = grids(channels);
    let others = others
        .into_iter()
        .map(|(window, roster)| OtherWindow {
            name: window.name.to_string(),
            pid: if open_here.contains(&window.name) { window.pid } else { 0 },
            roster,
        })
        .collect();

    WindowNow {
        view,
        arranged_tree,
        roster,
        numbering,
        agents,
        daemons,
        name,
        others,
        layouts,
        grids,
        asking,
        groups,
        quick_terminal,
    }
}

/// Whether this machine has told this window what it holds.
///
/// The difference between "this machine is empty" and "this machine has not answered yet", and
/// the reason asking for a tab waits for it. A daemon Zeno attached to already has a
/// session, and asking it for a tab in the moment before its first snapshot lands is a
/// window that opens onto a tab nobody asked for and leaves the one they did behind.
///
/// A daemon Zeno just started answers this true and holds nothing, which is the case the ask
/// exists for - it simply happens on that bootstrap rather than a moment before it. A daemon
/// still restoring has not said all it holds, and answers false until it says it is done.
pub(super) fn has_spoken(daemon: &DaemonId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.get(daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.health() == Health::Connected && !mirror.restoring()
    })
}

/// The first attached daemon on this machine, in the order the config named them, then any the
/// config does not name - the `local` Zeno finds for itself.
pub(crate) fn first_local_daemon(window: WindowId) -> Option<DaemonId> {
    local_daemons_in_order(window)
        .into_iter()
        .find_map(|(daemon, attached)| attached.then_some(daemon))
}

/// The daemon on this machine a window with nothing to show asks for its first tab: the first the
/// config names, waited for while its first attempt to attach is under way, so which machine a
/// window starts on does not depend on which answered first. `None` while it waits; a daemon
/// whose attach has failed once is passed over, though it is still retried.
pub(super) fn local_daemon_to_fill_from(window: WindowId) -> Option<DaemonId> {
    for (daemon, attached) in local_daemons_in_order(window) {
        if attached {
            return Some(daemon);
        }
        if on_its_first_attempt(&daemon) {
            return None;
        }
    }
    None
}

/// The daemons on this machine, configured ones first in the config's order, each with whether
/// this window is attached to it.
fn local_daemons_in_order(window: WindowId) -> Vec<(DaemonId, bool)> {
    let configured: Vec<DaemonId> = poison::lock(&startup::CONFIGURED_DAEMONS, "settings")
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|daemon| matches!(daemon.endpoint, Endpoint::Local { .. }))
        .map(|daemon| daemon.id.clone())
        .collect();
    let attached: Vec<DaemonId> = {
        let session = poison::lock(&SESSION, "session");
        session.windows[window]
            .composition
            .daemons()
            .filter(|daemon| matches!(daemon.endpoint, Endpoint::Local { .. }))
            .map(|daemon| daemon.id.clone())
            .collect()
    };
    let mut ordered: Vec<(DaemonId, bool)> =
        configured.iter().map(|daemon| (daemon.clone(), attached.contains(daemon))).collect();
    ordered.extend(
        attached
            .into_iter()
            .filter(|daemon| !configured.contains(daemon))
            .map(|daemon| (daemon, true)),
    );
    ordered
}

/// The first daemon this window is attached to at all, local or not.
///
/// The fallback for a request that has to reach some daemon and has no pane to find one
/// from. Kept apart from [`first_local_daemon`] rather than folded into it, because which of
/// the two a caller wants is a decision about whether Zeno is acting on its own or on
/// somebody's keystroke, and that is not a decision to make by default.
pub(crate) fn first_attached_daemon(window: WindowId) -> Option<DaemonId> {
    let session = poison::lock(&SESSION, "session");
    session.windows[window].composition.daemons().next().map(|daemon| daemon.id.clone())
}

/// Whether this window is following a daemon, or has one on its way. A configured daemon still
/// attaching counts: it is the one the window was pointed at, and following another in its place
/// would show a session nobody asked for.
pub(super) fn following_anything() -> bool {
    let followed = !poison::lock(&SESSION, "session").backends.is_empty();
    followed || attaching_anything()
}

pub(super) fn panes_followed() -> usize {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .values()
        .map(|backend| poison::lock(&backend.mirror, "mirror"))
        .map(|mirror| mirror.panes().count())
        .sum()
}

/// The directory a pane is sitting in.
///
/// What a new tab beside it starts in. Read here rather than left to the daemon because a new
/// tab has nothing to inherit from, so the daemon would start it in a home directory - and what
/// somebody pressing the key means is "where I already am".
///
/// `None` when the daemon does not hold the pane, or holds it and does not know the directory.
/// The two are one answer on purpose: both mean the request carries no directory and the daemon
/// decides, and a caller that told them apart would have nothing different to do about it.
pub(crate) fn cwd_of(daemon: &DaemonId, pane: &PaneId) -> Option<String> {
    let session = poison::lock(&SESSION, "session");
    let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
    let held = mirror.pane(pane)?;
    // An empty directory is the daemon saying it does not know, which is different from a
    // directory somebody chose - and a tab started in "" would be started in `/`.
    (!held.cwd.is_empty()).then(|| held.cwd.clone())
}

/// Which tab a daemon holds this pane in.
///
/// What "rename this tab" means when nobody named a tab: the one holding the pane the keyboard
/// is on. `None` when the daemon does not hold the pane, which is a pane that closed while a
/// keystroke was in flight rather than a state to recover from.
pub(crate) fn tab_of(daemon: &DaemonId, pane: &PaneId) -> Option<TabId> {
    let session = poison::lock(&SESSION, "session");
    let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
    Some(mirror.pane(pane)?.tab.clone())
}

/// Which followed daemon holds the tab Zeno calls this, if any followed one does.
///
/// What lets a caller name a tab and nothing else, on exactly the terms
/// [`daemon_holding`] gives a pane: a tab name is minted unique across every attached machine,
/// so saying which machine holds it would be asking for something the caller has no way to know.
///
/// The mirror, because it is what the window is actually showing - and a request about a tab
/// that has closed should be refused rather than sent.
pub(crate) fn daemon_holding_tab(tab: &TabId) -> Option<DaemonId> {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .iter()
        .find(|(_, backend)| poison::lock(&backend.mirror, "mirror").tab(tab).is_some())
        .map(|(id, _)| id.clone())
}

/// Which followed daemon holds this pane, and where in it.
///
/// A name is Zeno's own and unique across every attached machine, so exactly one daemon can
/// hold it. Two would mean one name was minted for two panes, which is a bug in the mint rather
/// than something a caller could have said more precisely - hence the warning rather than a
/// refusal, and the first answer rather than none.
pub(crate) fn locate(pane: &PaneId) -> Option<(DaemonId, TabId)> {
    poison::lock(&SESSION, "session").locate(pane)
}

/// Every daemon Zeno has started on this machine, checked, and marked where this window is
/// using one.
///
/// `None` means the shell named nowhere to write records, which is a different answer from an
/// empty list: one says nothing was remembered and the other says nothing is there.
///
/// `attached_here` is the only part a window can add that the record cannot, and it is the part
/// that decides whether ending a daemon costs this window anything. A window can only speak for
/// itself, which is why the field is named for that rather than for "in use".
pub(crate) fn daemon_census() -> Option<Vec<(records::Census, bool)>> {
    let directory = daemon_records_path()?;
    let attached: BTreeSet<String> = poison::lock(&SESSION, "session")
        .backends
        .values()
        .map(|backend| backend.socket_path.clone())
        .collect();
    Some(
        records::census(&directory, patience(records::PATIENCE))
            .into_iter()
            .map(|found| {
                let here = attached.contains(&found.socket);
                (found, here)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {

    /// Only a daemon known to be too old is said to be: one not yet connected may run plugins.
    #[test]
    fn a_daemon_too_old_for_plugins_is_said_to_be_after_what_else_is_said() {
        assert_eq!(too_old_for_plugins(None, "Its daemon"), None);
        assert_eq!(too_old_for_plugins(Some(true), "Its daemon"), None);
        let said = too_old_for_plugins(Some(false), "Its daemon").unwrap();
        assert!(said.starts_with("Its daemon is older than Lua plugins"), "{said}");
        assert!(said.contains("thresholds it already held"), "{said}");
        assert_eq!(joined("", Some("b".into())), "b");
        assert_eq!(joined("a.", Some("b".into())), "a. b");
        assert_eq!(joined("restarted: 1 pane lost", Some("b".into())), "restarted: 1 pane lost. b");
        assert_eq!(joined("a.", None), "a.");
    }

    use super::*;
}
