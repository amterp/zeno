//! What this process is holding open: daemons, their mirrors, and the attached panes.
//!
//! The runtime half of composition. Which daemons are attached and what each region shows
//! is a record in the core, judged by `composition.json` with no socket in sight; what is
//! here is the part that genuinely needs one - a follower per daemon, a bound socket per pane,
//! and the threads behind both.
//!
//! Keyed by daemon and by pane throughout, because both are plural: one window can show a
//! laptop and a devenv side by side. When daemons named their own panes, two of them both
//! handed out `w1:p1`; a pane's name is Muster's now and unique across machines, and the daemon
//! in the key is what says which machine to ask.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use muster_core::AgentState;
use muster_core::attention::{
    Alert, Asker, Attend, Attention, GroupKey, HumanNotice, Note, Noticed, Notifications,
};
use muster_core::canvas::{self, CanvasDocument, CanvasRead};
use muster_core::composition::{
    Composition, Daemon, DaemonId, Endpoint, FontSizeChange, FontSizes, Frame, HeldWindow,
    MusterTab, PaneKey, Presentation, RegionId, Saved, Step, View, ViewPane, WindowName, saved,
    zoom_filling,
};
use muster_core::config::Config;
use muster_core::daemon_settings::DaemonSettings;
use muster_core::diagnostics::{clock, log, poison};
use muster_core::equalize::{self, Evenly};
use muster_core::fields;
use muster_core::focus_history::FocusHistory;
use muster_core::helpers::{MakerHearing, quiet_in_effect};
use muster_core::input::{ImageInput, InputEvent, InputSink, PaneInput, PaneInputSettings};
use muster_core::intent::{
    ActionCaller, BackendChannel, BackendIntent, Branch, Grid, InTree, Maker, MoveDestination,
    NewPane, Outcome, PanePlacement, PluginActionStep, PluginAnswer, Refusal, Side,
};
use muster_core::making;
use muster_core::message_groups::{self, MessageGroup};
use muster_core::mirror::backend::{
    AgentFacts, ClosedPane, LayoutNode, PaneId, Progress, SplitAxis, TabId,
};
use muster_core::mirror::{Change, Health, Mirror, Restart, Restored};
use muster_core::names::Minter;
use muster_core::pane_address::{self, Address, Candidate};
use muster_core::pane_focus::PaneFocus;
use muster_core::pane_text::{PaneText, Scope};
use muster_core::problems::Severity;
use muster_core::reconnect;
use muster_core::respawn::{self, Decision, Ended, Ending, Respawns};
use muster_core::roster::{Numbering, Roster, RosterTab, TabStep};
use muster_core::spanning;
use muster_core::typeable::Ask;
use muster_daemon_client::backend::{DaemonBackend, DaemonInput};
use muster_daemon_client::follow::{Follower, Following, Notice};
use muster_daemon_client::{
    environment, handover, install as remote_install, launch, records, remote,
};
use muster_daemon_proto::install;
use muster_daemon_proto::launch::LAUNCH_PATIENCE;
use muster_ssh::{Forward, Remote, Reverse, WindowForward};

use crate::bridge_link::{PaneLink, Reports};
use crate::holding::Holding;
use crate::proto::{
    AskingChanged, AttentionChanged, BannersChanged, ClipboardWrite, Event, GroupsChanged,
    MessageGroup as GroupMessage, Names, PaneTypeable, PasteHeld, PresentationChanged, RaiseWindow,
    ReopenWindow, Request, RosterChanged, ShutWindow, ViewChanged, event, request,
};
use crate::watch::{self, Seen};
use crate::{command, convert, ffi, watchdog};

pub(crate) mod attaching;
pub(crate) mod banners;
pub(crate) mod conversation;
pub(crate) mod lifecycle;
pub(crate) mod machine_links;
mod other_installs;
mod partners;
pub(crate) mod posting;
pub(crate) mod problems;
mod starting_again;

use attaching::{
    APPLIED_DAEMONS, ATTACH_ENDED, ATTACHES, FIRST_SNAPSHOT, Implicitly, SET_GRACE, Unattached,
    attaching_anything, follow_implicitly_if_nothing_else, restore_late, runnable_daemon_binary,
    wait_for_attaches,
};
use lifecycle::{
    open_a_tab_if_the_window_is_empty, say_this_window_is_open, take_what_nobody_holds,
};
pub(crate) mod startup;

use problems::{clear_problem, raise_problem, reconcile_sidebar_with_problems};

use startup::{
    carried, commands_path, daemon_binary, daemon_records_path, machine_colors, pane_input,
    platform_locale, set_pane_input,
};

/// What Muster calls the daemon it found for itself.
///
/// The name for the one nobody named. A config file that lists daemons names its own, and
/// this is what a config-less Muster calls the daemon on this machine.
const LOCAL: &str = "local";

/// What each daemon is told about this window's settings (`muster_core::daemon_settings`),
/// held for daemons reached later and sent to every one followed now whenever it changes.
static SETTINGS: Mutex<Option<DaemonSettings>> = Mutex::new(None);

pub(crate) fn set_daemon_settings(settings: DaemonSettings) {
    // Stored under the session's lock, which `follow` holds while it reads these: a daemon
    // reached in between is told either by the loop here or by the value it reads.
    let session = poison::lock(&SESSION, "session");
    for backend in session.backends.values() {
        backend.follower.configure(&settings);
    }
    *poison::lock(&SETTINGS, "daemon-settings") = Some(settings);
}

pub(crate) fn set_open_urls(open_urls: muster_core::config::OpenUrls) {
    poison::lock(&SESSION, "session").open_urls = open_urls;
}

/// Whether `config.toml` allows `muster open` to open URLs in the desktop browser.
pub(crate) fn open_urls_allowed() -> bool {
    poison::lock(&SESSION, "session").open_urls.allowed()
}

/// Takes the file's answer about which agent states are worth interrupting somebody for.
///
/// Held on `Attention` rather than beside the other settings, because it is not a value
/// anything reads back - it decides what joins the unread set, and the unread set is there.
///
/// Anything the new answer silences is taken down, which is what makes a mute mean quiet
/// rather than "no new ones". Nothing is raised the other way: see `Attention::notifying`.
pub(crate) fn set_notifications(notifications: Notifications) {
    let stale = {
        let mut session = poison::lock(&SESSION, "session");
        session.banners.notifying(notifications.allows(Alert::Message));
        session.attention.notifying(notifications)
    };
    banners::announce();
    for asker in &stale {
        match asker {
            Asker::Pane(pane) => announce_attention(pane, Attend::Withdrawn),
            Asker::Group(group) => announce_message(group, Attend::Withdrawn),
        }
    }
}

/// Shows or puts away the roster, without asking what it was.
///
/// The half of [`toggle_sidebar`] that is not the toggle. Split out so a problem can open the
/// roster without a second copy of "write it, tell the shell, save it" - which is exactly the
/// kind of second copy that ends up forgetting the save.
fn set_sidebar(window: WindowId, shown: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let showing = &mut session.windows[window];
        if showing.presentation.sidebar == shown {
            return;
        }
        showing.presentation.sidebar = shown;
        (showing.name.clone(), showing.presentation.clone())
    };
    announce_presentation(&name, &presentation);
    publish("sidebar");
}

/// Makes the roster this wide, as far as its limits allow, and says what it settled on.
///
/// Saved rather than published, like the window's frame: a drag sends one of these per step and
/// nothing the window shows of a session has moved. The shell draws the width it is answered
/// with, so a drag past a limit settles at the limit.
pub(crate) fn set_sidebar_width(window: WindowId, width: f64) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let sized = &mut session.windows[window];
        sized.presentation = sized.presentation.clone().with_sidebar_width(width);
        let answer = (sized.name.clone(), sized.presentation.clone());
        save(&mut session, window);
        answer
    };
    announce_presentation(&name, &presentation);
}

/// Folds the roster's Hidden caption, or opens it, and says so.
///
/// Saved rather than published, as a width is: nothing the window shows of a session has moved,
/// only how much of its list is drawn.
pub(crate) fn set_hidden_collapsed(window: WindowId, collapsed: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let folded = &mut session.windows[window];
        folded.presentation.hidden_collapsed = collapsed;
        let answer = (folded.name.clone(), folded.presentation.clone());
        save(&mut session, window);
        answer
    };
    log::info("presentation.hidden", fields! { "collapsed" => collapsed });
    announce_presentation(&name, &presentation);
}

pub(crate) fn set_needs_you_folded(window: WindowId, folded: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let held = &mut session.windows[window];
        held.presentation.needs_you_folded = folded;
        let answer = (held.name.clone(), held.presentation.clone());
        save(&mut session, window);
        answer
    };
    announce_presentation(&name, &presentation);
}

pub(crate) fn set_tab_folded(window: WindowId, tab: &TabId, folded: bool) {
    {
        let mut session = poison::lock(&SESSION, "session");
        let held = &mut session.windows[window];
        if !held.composition.tabs().any(|held| &held.id == tab) {
            return;
        }
        if folded {
            held.presentation.folded_tabs.insert(tab.clone());
        } else {
            held.presentation.folded_tabs.remove(tab);
        }
    }
    publish("tab_folded");
}

/// Tells the shell the human's groups on every daemon, if they changed since it was last told.
///
/// Settled and sent under one lock of its own, as [`PUBLISHING`] does for a view: daemon threads
/// and the handler's call this, and one that settled first and sent second would leave the shell
/// on the older list.
fn announce_groups() {
    static TELLING: Mutex<()> = Mutex::new(());
    let _telling = poison::lock(&TELLING, "groups");
    let groups = {
        let mut session = poison::lock(&SESSION, "session");
        let held: Vec<(DaemonId, String, HumanNotice)> = session
            .backends
            .iter()
            .flat_map(|(daemon, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let notices = mirror.human_notices();
                notices
                    .map(|(group, notice)| (daemon.clone(), group.clone(), notice.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut groups = message_groups::listed(
            held.iter().map(|(daemon, group, notice)| (daemon, group, notice)),
        );
        for group in &mut groups {
            let key = GroupKey { daemon: group.daemon.clone(), group: group.group.clone() };
            group.partner_pane =
                session.partners.get(&key).and_then(|partner| partner.pane.clone());
        }
        if groups == session.groups_sent {
            return;
        }
        session.groups_sent.clone_from(&groups);
        groups
    };
    ffi::emit(&Event::new(event::Payload::GroupsChanged(GroupsChanged {
        groups: groups.into_iter().map(group_message).collect(),
    })));
}

fn group_message(group: MessageGroup) -> GroupMessage {
    GroupMessage {
        daemon_id: group.daemon.to_string(),
        group: group.group,
        unread: group.unread,
        to_you: group.to_you,
        partner_pane: group.partner_pane.map(|pane| crate::proto::MessageGroupPane {
            daemon_id: pane.daemon.to_string(),
            pane_id: pane.pane.to_string(),
        }),
    }
}

/// Where the first window's arrangement is written, as Startup says.
pub(crate) fn set_state_path(path: &str) {
    let mut session = poison::lock(&SESSION, "session");
    let first = session.front;
    session.windows[first].arrangement =
        (!path.is_empty()).then(|| (path.to_string(), String::new()));
}

/// Says where every window writes which window holds each tab, and which window this is.
///
/// Named after its arrangement, so a window that is reopened is the same window and comes back
/// to its tabs (MIP-2). The socket is how other windows tell whether this one is open.
///
/// On the session rather than in a static, because it describes this launch: a test that reset
/// the statics and not this would open its window as the last test's.
pub(crate) fn set_tab_holders(record: &str, arrangement: &str, socket: &str) {
    let mut session = poison::lock(&SESSION, "session");
    let mut holding = Holding::new(record, socket);
    let first = session.front;
    session.windows[first].name = holding.register(arrangement);
    session.holding = holding;
    session.boxes = conversation::Boxes::restore(record, arrangement);
}

/// A daemon found or started, and how it is reached.
#[derive(Debug)]
struct Reached {
    socket_path: String,
    remote_host: Option<String>,
    reverse: Option<WindowForward>,
    /// Whether Muster started it, rather than finding it already answering.
    started: bool,
    /// What to ask of a daemon found running that is older than the one this build carries.
    handover: Option<Handover>,
    /// Where this window answers on that daemon's machine, for a daemon on another one.
    far_window: Option<String>,
    /// How to start it again once it has gone, for a daemon Muster manages; `None` for a
    /// socket somebody named, which is theirs.
    start_again: bool,
}

/// An older daemon's panes, to be handed to this build's daemon once the window follows it.
#[derive(Debug)]
struct Handover {
    /// The daemon to hand them to, on the machine the older one is on.
    program: PathBuf,
    data: Option<PathBuf>,
    /// The version the older daemon said it is.
    running: String,
    /// Which run of that daemon was found, so that one already handed over is not asked again.
    instance: u64,
    before_following: bool,
    /// For a daemon on another machine, how to put this build's daemon there first.
    install: Option<Box<RemoteInstall>>,
}

/// This build's daemon, to be installed on the machine an older one runs on before that one is
/// asked to run it.
#[derive(Debug)]
struct RemoteInstall {
    remote: Remote,
    installed: remote::Installed,
    carried: remote_install::Carried,
}

/// What to ask of a daemon Muster found running rather than started, by how its version
/// compares with the one this build carries (`handover::age`).
///
/// Only a daemon Muster manages is asked: one found at the socket this install's daemon uses.
/// A socket somebody named in the config is somebody's own daemon, and replacing it is not
/// Muster's decision.
fn handover_for(
    daemon: &DaemonId,
    welcome: &muster_daemon_proto::Welcome,
    program: PathBuf,
    data: Option<PathBuf>,
) -> Option<Handover> {
    let running = welcome.daemon_version.clone();
    match handover::age(&running) {
        handover::Age::Older => Some(Handover {
            program,
            data,
            running,
            instance: welcome.instance,
            before_following: welcome.protocol.unwrap_or_default().minor
                < muster_daemon_proto::version::PANE_KINDS,
            install: None,
        }),
        handover::Age::Same => None,
        handover::Age::Newer => {
            log::info(
                "daemon.newer",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => &running,
                    "ours" => handover::OURS,
                },
            );
            None
        }
        handover::Age::Unreadable => {
            log::warn(
                "daemon.version_unreadable",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => &running,
                    "impact" => "it is adopted as it is and not asked to hand its panes to this \
                                 build's daemon, so fixes in that daemon do not reach them",
                    "check" => "which program is serving the socket; a daemon built by Muster \
                                always says a version of three numbers",
                },
            );
            None
        }
    }
}

/// What to ask of an older daemon found running on another machine: `handover_for`, with this
/// build's daemon to be installed there first, since the older daemon is what runs it. The
/// install is left to the thread that asks, so the machine's panes do not wait for an upload.
fn remote_handover(
    daemon: &DaemonId,
    welcome: &muster_daemon_proto::Welcome,
    remote: Remote,
    installed: &remote::Installed,
    carried: &remote_install::Carried,
) -> Option<Handover> {
    let mut handover = handover_for(daemon, welcome, installed.binary.clone(), None)?;
    handover.install = Some(Box::new(RemoteInstall {
        remote,
        installed: installed.clone(),
        carried: carried.clone(),
    }));
    Some(handover)
}

/// Puts this build's daemon on the machine the older one runs on. A failed install costs the
/// handoff and nothing else, because the older daemon is serving already.
fn installed_there(daemon: &DaemonId, install: &RemoteInstall) -> bool {
    let Err(detail) = remote::install(&install.remote, &install.installed, &install.carried) else {
        return true;
    };
    log::warn(
        "daemon.handover.uninstalled",
        fields! {
            "daemon" => daemon.to_string(),
            "detail" => detail,
            "impact" => "the older daemon there keeps serving, and is not asked to hand its \
                         panes over this launch",
            "check" => "that machine's disk space and its home directory",
        },
    );
    false
}

/// Asks an older daemon, on a thread of its own, to hand its panes to this build's daemon.
///
/// Off the window's way, because the new daemon's first launch can take most of a minute. The
/// follower already connected hears `Replaced` and connects again by itself. Asked once, and
/// not again until the next launch: a daemon that refused keeps every pane exactly as it was,
/// and asking again in a loop would only repeat the refusal.
fn hand_over_later(daemon: &DaemonId, socket: String, handover: Handover) {
    let daemon = daemon.clone();
    let spawned =
        std::thread::Builder::new().name(format!("muster-handover-{daemon}")).spawn(move || {
            if handover.install.as_deref().is_some_and(|install| !installed_there(&daemon, install))
                || !finished_restoring(&daemon)
            {
                return;
            }
            let asked = ask_to_hand_over(&daemon, &socket, &handover);
            said_how_it_went(&daemon, &handover.running, asked);
        });
    if let Err(error) = spawned {
        log::warn(
            "daemon.handover.unasked",
            fields! {
                "error" => error.to_string(),
                "impact" => "an older daemon goes on serving without being asked to hand over",
                "check" => "whether this process has run out of threads",
            },
        );
    }
}

fn hand_over_before_following(
    daemon: &DaemonId,
    socket: &str,
    handover: &Handover,
) -> Result<(), Unattached> {
    if handover.install.as_deref().is_some_and(|install| !installed_there(daemon, install)) {
        return Err(Unattached::Failed("Muster could not install the newer daemon".into()));
    }
    let asked = ask_to_hand_over(daemon, socket, handover);
    let attachment = match &asked {
        Ok(_) => Ok(()),
        Err(handover::NotHanded::Kept(reason)) => {
            Err(Unattached::Lasting(format!("the older daemon kept its panes: {reason}")))
        }
        Err(handover::NotHanded::NotReady(reason) | handover::NotHanded::Gone(reason)) => {
            Err(Unattached::Failed(reason.clone()))
        }
        Err(handover::NotHanded::Unanswered) => {
            Err(Unattached::Failed("the older daemon did not answer the handoff request".into()))
        }
    };
    if asked.is_ok() {
        said_how_it_went(daemon, &handover.running, asked);
    }
    attachment
}

fn ask_to_hand_over(
    daemon: &DaemonId,
    socket: &str,
    handover: &Handover,
) -> Result<handover::Handed, handover::NotHanded> {
    log::info(
        "daemon.handover.asking",
        fields! {
            "daemon" => daemon.to_string(),
            "running" => &handover.running,
            "ours" => handover::OURS,
            "program" => handover.program.display().to_string(),
        },
    );
    handover::hand_over(
        Path::new(socket),
        &handover.program,
        handover.data.as_deref(),
        handover.instance,
    )
}

/// Waits until `daemon` has finished bringing back its saved tabs, which is when it will
/// consider handing them over: before then it refuses, and a refusal that would have been a
/// yes seconds later would stand until the next launch.
///
/// False when the window stopped following it meanwhile, or it took longer than a launch may.
fn finished_restoring(daemon: &DaemonId) -> bool {
    let deadline = std::time::Instant::now() + LAUNCH_PATIENCE;
    loop {
        let restoring = {
            let session = poison::lock(&SESSION, "session");
            let Some(backend) = session.backends.get(daemon) else { return false };
            poison::lock(&backend.mirror, "mirror").restoring()
        };
        if !restoring {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            log::warn(
                "daemon.handover.unasked",
                fields! {
                    "daemon" => daemon.to_string(),
                    "detail" => "it was still bringing back its saved tabs",
                    "impact" => "the older daemon keeps serving every pane and is not asked to \
                                 hand them over this launch",
                    "check" => "the daemon's log beside its socket, for what it is restoring; \
                                Muster asks again at its next launch",
                },
            );
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Logs how a handoff this window asked for went, and says so as a problem when the older
/// daemon is still serving or has gone. Each problem claims only what is known.
fn said_how_it_went(
    daemon: &DaemonId,
    running: &str,
    asked: Result<handover::Handed, handover::NotHanded>,
) {
    let key = format!("handover:{daemon}");
    let ours = handover::OURS;
    match asked {
        Ok(handover::Handed::Over(serving)) => log::info(
            "daemon.handed_over",
            fields! {
                "daemon" => daemon.to_string(),
                "from" => running,
                "to" => serving.daemon_version,
            },
        ),
        Ok(handover::Handed::ByAnother(serving)) => log::info(
            "daemon.handover.by_another",
            fields! {
                "daemon" => daemon.to_string(),
                "from" => running,
                "to" => serving.daemon_version,
            },
        ),
        Err(handover::NotHanded::Kept(reason)) => {
            log::warn(
                "daemon.handover.refused",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => running,
                    "ours" => ours,
                    "detail" => &reason,
                    "impact" => "the older daemon keeps serving every pane as it was; fixes in \
                                 the newer daemon do not reach them until it is handed over or \
                                 restarted",
                    "check" => "the older daemon's log beside its socket, which says why it \
                                refused; Muster asks again at its next launch",
                },
            );
            raise_problem(
                &key,
                Severity::Warning,
                &format!(
                    "The daemon {daemon} is version {running} and this Muster carries {ours}, and \
                     it did not hand its panes to the newer one: {reason}. Its panes keep \
                     running and nothing in them is lost; the newer daemon's fixes reach them \
                     only once it hands over, which Muster asks for again at its next launch."
                ),
            );
        }
        Err(handover::NotHanded::NotReady(detail)) => {
            let message = format!("Muster could not finish the handoff for {daemon}: {detail}.");
            raise_problem(&key, Severity::Warning, &message);
        }
        Err(handover::NotHanded::Gone(detail)) => {
            log::warn(
                "daemon.handover.gone",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => running,
                    "ours" => ours,
                    "detail" => &detail,
                    "impact" => "nothing serves that daemon's socket, so its panes may have \
                                 ended with it; the window reconnects if a daemon serves there \
                                 again",
                    "check" => "the older daemon's log and stderr beside its socket, for why it \
                                stopped, and whether its pane processes are still running",
                },
            );
            raise_problem(
                &key,
                Severity::Warning,
                &format!(
                    "Muster asked the daemon {daemon} (version {running}) to hand its panes to \
                     the one this Muster carries ({ours}), and it stopped answering: {detail}. \
                     Its log beside its socket says why."
                ),
            );
        }
        Err(handover::NotHanded::Unanswered) => {
            log::warn(
                "daemon.handover.unanswered",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => running,
                    "ours" => ours,
                    "impact" => "the handoff may still be under way; the window reconnects by \
                                 itself if it goes through, and keeps the older daemon if not",
                    "check" => "the older daemon's log beside its socket, for how far the \
                                handoff got",
                },
            );
            raise_problem(
                &key,
                Severity::Warning,
                &format!(
                    "Muster asked the daemon {daemon} (version {running}) to hand its panes to \
                     the one this Muster carries ({ours}), and it has not answered. The handoff \
                     may still be under way; the window reconnects by itself if it goes \
                     through."
                ),
            );
        }
    }
}

/// What every pane this window makes is handed beyond what its daemon gives it: the window's own
/// socket, so a program in the pane can drive the window it is drawn in. The daemon gives the
/// pane its name (`MUSTER_PANE`) itself, from the request that makes it.
///
/// A path on the pane's own machine, which is the only kind a program there can dial. For a pane
/// on this machine that is where the window listens (`window`); for one on another machine it is
/// where the ssh master forwards the window to over there (`far_window`, [`window_over_there`]).
fn pane_environment(
    window: Option<String>,
    far_window: Option<String>,
    remote: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(socket) = window.or(far_window) {
        env.insert(environment::WINDOW_SOCKET.to_string(), socket);
    }
    if remote {
        env.insert(environment::BROWSER.to_string(), environment::BROWSER_VALUE.to_string());
    }
    env
}

/// This window's name on other machines, drawn once for the life of the process.
///
/// Not the pid its socket here is named after: two laptops can attach one devenv, and a pid is
/// unique only on its own machine. Drawn from the mint panes and tabs are named from, which is
/// unique across machines by construction.
static WINDOW_NAME: LazyLock<String> = LazyLock::new(|| Minter::default().window());

/// Where this window answers on the machine a daemon's `remote_socket` is on, and the socket here
/// that path reaches. `None` when this window is not listening, or the daemon's path is not one a
/// sibling can be put beside.
///
/// Beside the daemon's own socket, because that directory is Muster's on that machine and is
/// known however the daemon was named: the config can give its socket outright, and then there
/// is no home over there to work from.
fn window_over_there(remote_socket: &str) -> Option<Reverse> {
    let local_path = command::listening_at()?;
    Some(Reverse { remote_path: window_beside(remote_socket, &WINDOW_NAME)?, local_path })
}

/// `window-<install>-<window>.sock` beside a daemon's socket, the install being that socket's
/// own name. A pane whose window has quit asks the sockets beside its own that share its name
/// up to the window (`muster-cli/src/dial.rs`, `siblings`), so the install in it keeps two
/// Musters forwarding to one machine from answering for each other.
fn window_beside(remote_socket: &str, window: &str) -> Option<String> {
    let remote = Path::new(remote_socket);
    let directory = remote.parent().filter(|_| remote.is_absolute())?;
    let install = remote.file_stem()?.to_str()?;
    Some(directory.join(format!("window-{install}-{window}.sock")).to_string_lossy().into_owned())
}

fn reach(daemon: &DaemonId, endpoint: &Endpoint) -> Result<Reached, Unattached> {
    match endpoint {
        // A socket somebody named is a daemon somebody chose. Taken as asked for, and left
        // alone: this is the deliberate way out of the arrangement below.
        Endpoint::Local { socket_path: Some(path) } => Ok(Reached {
            socket_path: path.clone(),
            remote_host: None,
            reverse: None,
            started: false,
            handover: None,
            far_window: None,
            start_again: false,
        }),
        Endpoint::Local { socket_path: None } => {
            let here = start_here("this window has no session behind it")?;
            other_installs::look_beside(here.socket_path.clone());
            let handover = (here.reached == launch::Reached::Adopted)
                .then(|| {
                    handover_for(
                        daemon,
                        &here.welcome,
                        here.binary.into(),
                        here.data.map(Into::into),
                    )
                })
                .flatten();
            Ok(Reached {
                socket_path: here.socket_path,
                remote_host: None,
                reverse: None,
                started: here.reached == launch::Reached::Started,
                handover,
                far_window: None,
                start_again: true,
            })
        }
        Endpoint::Ssh { host, options, socket_path } => {
            let info = machine_links::get(daemon, host, options, socket_path.as_deref())?;
            let reverse = window_over_there(&info.remote_socket);
            let far_window = reverse.as_ref().map(|reverse| reverse.remote_path.clone());
            let forward = Forward {
                host: host.clone(),
                options: options.clone(),
                local_socket: info.local_socket.clone(),
                control_path: info.control_socket,
                remote_socket: info.remote_socket,
                reverse,
            };
            let handover = info.remote_home.as_deref().and_then(|home| {
                let installed = remote::Installed::in_home(Path::new(home));
                let (_, welcome) = muster_daemon_client::dial(
                    Path::new(&info.local_socket),
                    muster_daemon_proto::ConnectionKind::Control,
                    "muster SSH handover",
                )
                .ok()?;
                remote_handover(
                    daemon,
                    &welcome,
                    Remote::of(&forward).only_master(),
                    &installed,
                    &carried(),
                )
            });
            Ok(Reached {
                socket_path: info.local_socket,
                remote_host: Some(host.clone()),
                reverse: far_window.is_some().then(|| WindowForward::start(forward)),
                started: info.started,
                handover,
                far_window,
                start_again: false,
            })
        }
    }
}

/// This machine's daemon as `reach` found it: answering already, or started.
struct StartedHere {
    reached: launch::Reached,
    welcome: muster_daemon_proto::Welcome,
    socket_path: String,
    binary: String,
    data: Option<String>,
}

/// Finds Muster's own daemon on this machine answering, or starts it: what attaching it does,
/// and what starting it again does once it has gone. `impact` is what a failure costs, for the
/// sentence that reports one.
fn start_here(impact: &str) -> Result<StartedHere, Unattached> {
    let inherited: BTreeMap<String, String> = std::env::vars().collect();
    let home = install::muster_home(|name| inherited.get(name).cloned()).ok_or_else(|| {
        Unattached::Lasting(
            "Muster cannot work out where its daemon's socket goes, because nothing in the \
             environment says where home is - neither MUSTER_HOME nor HOME. This window will \
             render nothing. Give the daemon a `socket` in the config file to say outright."
                .to_string(),
        )
    })?;
    let socket = install::socket_path(&home);
    let binary = runnable_daemon_binary()?;
    let given = environment::for_daemon(
        &inherited,
        platform_locale().as_deref(),
        commands_path().as_deref(),
    );
    let data = poison::lock(&startup::DAEMON_DATA, "daemon-data").clone();
    let (reached, welcome) = launch::ensure_running(&launch::Launch {
        binary: binary.as_ref(),
        data: data.as_deref().map(Path::new),
        socket: &socket,
        environment: &given,
        impact,
    })?;
    let socket_path = socket.display().to_string();
    // Written down only when Muster started it. An adopted daemon belongs to whoever started it,
    // and offering it in Muster's own census would be offering somebody a process to end on
    // Muster's word.
    if reached == launch::Reached::Started
        && let Some(directory) = daemon_records_path()
    {
        records::started(&directory, &socket_path);
    }
    Ok(StartedHere { reached, welcome, socket_path, binary, data })
}

/// Everything one attached pane needs to be typed into.
#[derive(Debug)]
pub(crate) struct AttachedPane {
    pub(crate) input: PaneInput,
    /// The socket its bridge reports on. Held because dropping it unlinks the socket and stops
    /// the listener.
    link: Arc<PaneLink>,
}

impl AttachedPane {
    pub(crate) fn link_path(&self) -> &str {
        self.link.socket_path()
    }
}

/// One daemon this process is following.
#[derive(Debug)]
struct Backend {
    mirror: Arc<Mutex<Mirror>>,
    remote_host: Option<String>,
    reverse: Option<WindowForward>,
    /// Whether Muster started this daemon rather than attaching to one already answering.
    ///
    /// Kept because ending a daemon is a decision somebody has to make about a process holding
    /// work, and "did we start it" is the one thing about it nothing else can reconstruct.
    started: bool,
    /// Where this daemon was actually found, as opposed to how it was asked for: for a remote
    /// one, the local end of its forward, which is what its panes' bridges dial.
    socket_path: String,
    /// How this daemon is asked for changes. One per daemon, because structure belongs to the
    /// daemon rather than to any pane in it.
    channel: Arc<dyn BackendChannel>,
    /// Where its panes' keystrokes go, one connection for all of them.
    input: Arc<dyn InputSink>,
    images: Arc<ImageInput>,
    /// Held because dropping it hangs up and stops following.
    follower: Follower,
    /// Whether to start this machine's daemon again if it stops answering.
    start_again: bool,
}

/// Everything this process holds open, and the windows it holds it for.
#[derive(Debug, Default)]
pub(crate) struct Session {
    backends: BTreeMap<DaemonId, Backend>,
    tab_color_generation: u64,

    /// Daemons a test has the window treat as speaking a protocol from before spanning trees,
    /// since the suite runs only daemons built from this commit (`crate::testing`).
    before_spanning: BTreeSet<DaemonId>,

    /// How many changes to a spanning tab a test has asked to read every part's copy one
    /// generation behind what it holds, as a window does when a newer write lands between reading
    /// the copies and writing the change (`crate::testing`).
    stale_reads: u32,

    /// Machines whose next write of a tab's tree a test has the window treat as refused, as a part
    /// that moved on or went away refuses one (`crate::testing`).
    refusing_tree_writes: BTreeSet<DaemonId>,

    /// Parts of tabs found taken out of their tab while their machine was unreachable, to be moved
    /// into a tab of their own once the session's lock is let go ([`Session::part_ways`]).
    departing: Vec<Departure>,

    /// Whether `muster open` may open URLs in the desktop browser (`open_urls` in `config.toml`).
    open_urls: muster_core::config::OpenUrls,

    /// Nested rather than keyed by a pair, so that finding the pane a keystroke is for costs
    /// two lookups and no allocation - a pair key would have to be built, and building one
    /// means cloning both ids on a path that runs per keystroke.
    panes: BTreeMap<DaemonId, BTreeMap<PaneId, Arc<AttachedPane>>>,

    /// Names the next pane's socket. A counter rather than the pane's id: a Unix socket path
    /// has about a hundred bytes to spend and the temporary directory has already spent half
    /// of them, and a backend is free to spell an id with characters a path cannot hold.
    next_socket: u64,

    /// Which window this is, and which window holds each tab.
    ///
    /// A window lists only the tabs it holds (kan a_2Mhi0EZlv). What the composition holds is
    /// kept in line with this, and this is kept in line with the file every window shares.
    holding: Holding,

    /// Whether the shell has said this process is going away.
    ///
    /// Read by everything that would start a bridge on its own. Quitting ends the ssh masters,
    /// which ends every devenv bridge riding them, and a window that answered each of those
    /// endings with a replacement would spend its last moments starting bridges it is about to
    /// kill - and end its run log on seven lines that read as a fault.
    quitting: bool,

    /// Which agents have been seen, and so which are `done`.
    ///
    /// Beside the mirrors rather than inside one, because it spans them: a window is focused
    /// or it is not, and that answers for a laptop's panes and a devenv's at once.
    attention: Attention,

    /// What the shell was last told of whether anything is asking ([`announce_asking`]).
    told_asking: Option<bool>,
    asking_previews: BTreeMap<GroupKey, (u64, String)>,

    /// Which pane has been told it has the keyboard of this window, for a program that asked
    /// to hear it. Spans the daemons for the reason attention does.
    pane_focus: PaneFocus,

    /// When this window saw each pane's agent last change state, in milliseconds since the
    /// epoch: what a pane says while its daemon does not know when the state began, as after a
    /// restart or from a daemon too old to say.
    ///
    /// Stamped here rather than in the mirror, which is a pure fold over what a daemon said.
    state_since: BTreeMap<PaneKey, i64>,

    /// The daemons this window cannot reach, and since when, in milliseconds since the epoch.
    /// Every pane on one reads `unreachable` from that moment, its last state kept beside it,
    /// until the daemon answers again (`fn health`).
    unreachable_since: BTreeMap<DaemonId, i64>,

    /// The panes last seen with no agent in them, so that a maker's helpers are told again
    /// whether they are quiet only when its agent comes or goes, not on every change to it.
    seen_agentless: BTreeSet<PaneId>,

    /// The human's groups as the shell was last told them, so it is told only of a change.
    groups_sent: Vec<MessageGroup>,
    partners: BTreeMap<GroupKey, partners::Partner>,

    /// The banners for messages to the human (`banners`), and what the shell was last told of
    /// them.
    banners: muster_core::banners::Banners,
    banners_sent: BannersChanged,

    /// One copy of each group's log and members while some window shows its conversation,
    /// shared by every window showing it (`conversation`).
    conversations: BTreeMap<GroupKey, conversation::Shared>,
    boxes: conversation::Boxes,

    /// How big each pane's text is, for the panes somebody has sized.
    ///
    /// Beside the chrome rather than inside it, because it is not one answer about the window.
    /// It spans the daemons all the same: a window shows a laptop's panes and a devenv's, and
    /// the chord that sizes one has no reason to care which machine it is on.
    font_sizes: FontSizes,

    /// Which panes have had a bridge end, and how recently.
    ///
    /// Beside the sizes and spanning the daemons for the same reason: a laptop pane and a
    /// devenv pane both have bridges, and the rule for replacing one is the same either way -
    /// though it is a devenv the rule was written for, since it is an ssh that dies when a
    /// laptop changes network.
    respawns: Respawns,

    /// Where every pane and tab this window makes gets its name, whichever daemon it is on:
    /// names are unique across machines, so one minter draws them all.
    minter: Arc<Mutex<Minter>>,

    /// The windows this process shows, each with everything that is its alone.
    windows: Windows,

    /// The window most recently in front: the one a request naming no window is about, and the
    /// one whose panes attention counts as seen.
    front: WindowId,
}

/// One window's own state: what it holds and shows, beside the daemons every window shares.
#[derive(Debug)]
pub(crate) struct Window {
    /// What the record of which window holds each tab calls it, after its arrangement:
    /// `window-2`.
    name: WindowName,

    composition: Composition,

    /// Machines this window has asked for a first tab, once each.
    ///
    /// A window with nothing to show asks a machine for a tab, and a rule with no record of
    /// having asked would ask again on every event any machine sent until the tab arrived.
    ///
    /// **Never emptied.** A machine is asked at most once for the life of this window, which is
    /// what makes closing a machine's last pane leave it empty instead of getting a fresh shell
    /// a moment later (kan a_2I6h18OU6). A daemon that refuses is left in here for the sharper
    /// version of the same reason: a rule that retried a refusal would retry it forever.
    tabs_asked_of: BTreeSet<DaemonId>,

    /// The closed panes a daemon remembers that this window showed as they closed, for a bare
    /// reopen here to bring back its own rather than another window's.
    closed_here: BTreeSet<PaneId>,

    /// Set while a pane this window shows is being hidden, so that if hiding it leaves the
    /// window showing nothing, the window asks for a tab even of a machine in `tabs_asked_of`.
    /// Hiding a pane is putting it away rather than being finished with the machine, which is
    /// the case that set is about.
    hiding: bool,

    /// The arrangement this window opened from, kept while `awaiting` is not empty.
    left: Option<Saved>,

    /// The daemons whose part of `left` is waiting for them to answer: configured, still
    /// attaching when the window opened, and holding something `left` names. Their part is put
    /// back when they arrive (`restore_late`) and written back meanwhile (`save`).
    awaiting: BTreeSet<DaemonId>,

    /// The machines this window followed when it was last open that its config no longer names:
    /// taken out of the config, so their panes leave every tab this window holds (MIP-8,
    /// section 7). Each that is not followed again counts in every merge as a machine that has
    /// said it holds nothing ([`Window::count_departed`]), and is saved with the arrangement so
    /// that a tab none of whose machines answered this launch is written without it on a later
    /// one.
    departed: BTreeMap<DaemonId, Daemon>,

    /// Panes taken out with Remove from Tab, saved until their machine answers.
    removed: BTreeSet<(TabId, PaneId)>,

    /// Tab parts from machines taken out of the config, saved until their machine answers.
    departed_parts: BTreeSet<(TabId, DaemonId)>,

    /// The window's own chrome, which spans the daemons for the same reason attention does.
    presentation: Presentation,

    /// The tab a numbered chord has just named.
    ///
    /// The whole of the numbered chords' state, and it is here because on macOS a chord is
    /// a menu item and a menu item's only way to say anything is to dispatch a request - so
    /// this side is the only side that sees both presses. A flag in the shell would be
    /// unreachable from a test, the corpus and the CLI alike.
    ///
    /// Advisory rather than authoritative: [`Session::numbering`] derives what is numbered
    /// from this *and* the roster every time, so a tab that closed while it was armed reads
    /// as disarmed rather than wedging the chords.
    armed: Option<TabId>,

    /// The panes this window's keyboard has been on, for the mouse's back and forward buttons.
    ///
    /// A window's own, because back means the pane somebody was in before in the window they are
    /// looking at: one history for every window would walk into whichever window was used last.
    /// Spans the daemons, because a step back from a devenv pane can land on a laptop one.
    focus_history: FocusHistory,
    last_keyboard: Option<PaneKey>,

    /// The last view and roster the shell was sent, so one it already has is not sent again.
    ///
    /// Each costs the shell main-thread work - a forced layout per region, two sidebar diffs,
    /// every badge redrawn - and many republishes change nothing: focusing the pane that
    /// already has the keyboard, a daemon echoing an arrangement the window already holds.
    sent: Sent,

    /// Where this window's arrangement is remembered, and what was last written there.
    ///
    /// The text rather than the record, so that deciding whether to write is a string compare
    /// against what is actually on disk. Composition settles on every publish and publishes
    /// happen on every agent transition, so most of them have nothing to save.
    ///
    /// None means remember nothing, which is what a shell that found nowhere to write says and
    /// what every test that never sets one gets.
    arrangement: Option<(String, String)>,

    /// Where this window is between being taken on and being closed.
    lifecycle: Lifecycle,

    /// What this launch was asked to go to, if anything: a closed window reopened onto one of its
    /// tabs, because somebody went to it from another window.
    ///
    /// After everything else in `open`, so the tab is one this window has restored. A name that is
    /// no longer there is logged rather than refused: the window has opened, and wherever it was
    /// left is a fine place for it to be.
    show: Option<String>,

    /// The machine this window's first tab is asked of when it has none, in place of the first
    /// one on this machine: `muster window new --daemon`.
    first_tab_on: Option<DaemonId>,

    /// A tab this window opens onto, taken from whichever window holds it: `muster window new
    /// --tab`. Brought in as it opens, before it would ask a machine for a tab of its own.
    brings: Option<TabId>,

    /// True when Muster opened the roster itself to show an error, having found it closed.
    /// Kept so that clearing the last error can put it back the way somebody left it -
    /// borrowing the roster is defensible, keeping it is not.
    opened_sidebar: bool,

    /// The errors outstanding while this window's roster was last on screen, or that it was
    /// opened for. Somebody who put the roster away with these standing has seen them, so they
    /// do not open it again, however often their sentences change; an error not among them does.
    /// One that clears leaves the set, so the same error coming back later is news again.
    shown_errors: BTreeSet<String>,

    /// How many bridges each of this window's panes had been given, in any window, when the
    /// pane came into this one.
    ///
    /// A view's `bridge_restarts` says how many times *this window* has replaced a pane's
    /// bridge, which is what decides whether its next one takes the terminal over. The count of
    /// replacements is the session's, since one policy replaces every window's bridges, so a
    /// window reports it less what the pane had when it arrived: a tab moved here from the
    /// window beside it starts at zero rather than with that window's history.
    bridge_baselines: BTreeMap<PaneKey, u32>,

    conversations: BTreeMap<GroupKey, conversation::Showing>,
}

/// Where a window is between being taken on and being closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    /// Taken on, and not yet worked out what it is showing: every window between being taken on
    /// and [`open`], including a closed one on its way back.
    ///
    /// A window with nothing on screen means two different things either side of this, and the
    /// readers turn on the difference. Before it opens, the composition is empty because nobody
    /// has decided yet and [`open`] is about to; after, empty is an answer.
    ///
    /// Nothing writes the arrangement while a window is here. A composition nobody has opened yet
    /// is empty, and an empty one saved over the file is a window that comes back with no tabs at
    /// all - the exact loss the file exists to prevent. It is not hypothetical: the shell reports
    /// its frame as soon as the window has one, which is before it asks the core to open anything,
    /// so without this a launch would blank the arrangement it was about to restore.
    ///
    /// Nothing opens a region here either. The daemons are followed on one request and the window
    /// is opened on another, and the app builds a renderer, a menu and a window in between, so a
    /// daemon's first bootstrap lands in that gap - and the standing rule that a daemon with
    /// nothing on screen gets a region would answer it there, before the saved arrangement has
    /// been read. The restore then added its own region onto the same tab, which is a pane drawn
    /// twice and a bridge that cannot attach.
    ///
    /// It also keeps `--renderer-check` from overwriting somebody's arrangement with the empty
    /// window it deliberately opens.
    Unopened,
    /// Open, and drawn by the shell.
    Open,
    /// Open, and the shell has been asked to close it (`ShutWindow`) and has not yet said it
    /// closed or that it could not.
    ///
    /// Still drawn and still saved, but counted as closed by [`ask_to_close_window`], so two
    /// closes asked at once cannot both leave one window and together close the last.
    Closing,
    /// Somebody closed it, and it has not been opened again since.
    ///
    /// A closed window holds its tabs in the record only, as a closed window in another process
    /// does, so nothing here may give it a tab or a region: it would be bound sockets and a
    /// composition for a window nobody can see.
    Closed,
}

/// Whether any window is open here to run an action in.
pub(crate) fn has_open_window() -> bool {
    poison::lock(&SESSION, "session").windows.values().any(Window::is_open)
}

impl Window {
    /// Whether the shell is drawing this window, including one it has been asked to close.
    fn is_open(&self) -> bool {
        matches!(self.lifecycle, Lifecycle::Open | Lifecycle::Closing)
    }

    fn is_closed(&self) -> bool {
        self.lifecycle == Lifecycle::Closed
    }
}

impl Window {
    /// Counts each machine taken out of the config, and not followed again since, as having
    /// said it holds nothing, unless the merge already has its word.
    fn count_departed(
        &self,
        settled: &mut BTreeMap<DaemonId, bool>,
        followed: &BTreeMap<DaemonId, Backend>,
    ) {
        for machine in self.departed.keys().filter(|machine| !followed.contains_key(*machine)) {
            settled.entry(machine.clone()).or_insert(true);
        }
    }
}

impl Default for Window {
    /// The window of a session nobody has started, named as the holders record names a window
    /// that remembers nothing, so the two agree before startup says otherwise.
    fn default() -> Window {
        Window {
            name: crate::holding::first_unnamed(),
            composition: Composition::default(),
            tabs_asked_of: BTreeSet::new(),
            closed_here: BTreeSet::new(),
            hiding: false,
            left: None,
            awaiting: BTreeSet::new(),
            departed: BTreeMap::new(),
            removed: BTreeSet::new(),
            departed_parts: BTreeSet::new(),
            presentation: Presentation::default(),
            armed: None,
            focus_history: FocusHistory::new(),
            last_keyboard: None,
            sent: Sent::default(),
            arrangement: None,
            lifecycle: Lifecycle::Unopened,
            show: None,
            first_tab_on: None,
            brings: None,
            opened_sidebar: false,
            shown_errors: BTreeSet::new(),
            bridge_baselines: BTreeMap::new(),
            conversations: BTreeMap::new(),
        }
    }
}

impl Window {
    /// What a window is once somebody has closed it: its name and its arrangement, attached to
    /// the machines it was, and nothing else.
    ///
    /// Everything it was showing is dropped rather than kept for a reopen, because a reopen
    /// restores from the arrangement and the record - the same path a closed window in another
    /// process comes back by. The machines stay, because restoring a tab onto one needs it.
    fn closed(&self) -> Window {
        let mut closed = Window {
            name: self.name.clone(),
            arrangement: self.arrangement.clone(),
            lifecycle: Lifecycle::Closed,
            ..Window::default()
        };
        for daemon in self.composition.daemons().cloned() {
            closed.composition.attach_daemon(daemon);
        }
        closed
    }
}

/// Which of this process's windows, for as long as it runs.
///
/// A number rather than the window's name, because a request is resolved to one on the path every
/// keystroke takes, and a name would be a string compared and cloned there.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WindowId(u32);

/// This process's windows.
///
/// Never empty, and a window is never taken out: one that closes keeps its tabs (MIP-2), so it
/// stays here to be reopened. That is what lets a [`WindowId`] index this without a lookup that
/// can fail between one lock and the next.
#[derive(Debug)]
struct Windows(BTreeMap<WindowId, Window>);

impl Default for Windows {
    /// The one window a process starts with, before anybody has opened another.
    fn default() -> Windows {
        Windows(BTreeMap::from([(WindowId::default(), Window::default())]))
    }
}

impl Windows {
    /// Takes another window on, and answers its id.
    fn add(&mut self, window: Window) -> WindowId {
        let id = WindowId(self.0.keys().next_back().map_or(0, |last| last.0 + 1));
        self.0.insert(id, window);
        id
    }

    fn ids(&self) -> Vec<WindowId> {
        self.0.keys().copied().collect()
    }

    /// The windows that are open, which are the ones a shell is drawing.
    fn opened(&self) -> Vec<WindowId> {
        self.iter().filter(|(_, window)| window.is_open()).map(|(id, _)| id).collect()
    }

    fn iter(&self) -> impl Iterator<Item = (WindowId, &Window)> {
        self.0.iter().map(|(id, window)| (*id, window))
    }

    fn values(&self) -> impl Iterator<Item = &Window> {
        self.0.values()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        self.0.values_mut()
    }

    /// The window a name means, if it is one of these.
    fn named(&self, name: &str) -> Option<WindowId> {
        self.iter().find(|(_, window)| window.name.as_str() == name).map(|(id, _)| id)
    }
}

impl std::ops::Index<WindowId> for Windows {
    type Output = Window;

    fn index(&self, id: WindowId) -> &Window {
        self.0.get(&id).unwrap_or_else(|| unknown_window(id))
    }
}

impl std::ops::IndexMut<WindowId> for Windows {
    fn index_mut(&mut self, id: WindowId) -> &mut Window {
        self.0.get_mut(&id).unwrap_or_else(|| unknown_window(id))
    }
}

/// An id no window here was given, which nothing outside this file can make.
fn unknown_window(id: WindowId) -> ! {
    panic!(
        "no window has the id {}: ids are handed out here and windows are never taken out, \
         so this is a bug in the core",
        id.0
    )
}

#[derive(Debug, Default)]
struct Sent {
    view: Option<ViewChanged>,
    roster: Option<RosterChanged>,
    asking: Option<Vec<crate::proto::AskingEntry>>,
}

impl Sent {
    /// Remembers `view`, and says whether the shell has yet to see it.
    fn view(&mut self, view: &ViewChanged) -> bool {
        if self.view.as_ref() == Some(view) {
            return false;
        }
        self.view = Some(view.clone());
        true
    }

    fn roster(&mut self, roster: &RosterChanged) -> bool {
        if self.roster.as_ref() == Some(roster) {
            return false;
        }
        self.roster = Some(roster.clone());
        true
    }
}

pub(crate) static SESSION: LazyLock<Mutex<Session>> =
    LazyLock::new(|| Mutex::new(Session::default()));

/// Held from settling what the shell is to be sent until it has been sent.
///
/// `Session::sent` remembers the last view and roster so that neither is sent twice, which is
/// only true if they reach the shell in the order they were remembered. Publishes run on the
/// main thread, daemon threads and the watchdog's; without this, one settled first could be
/// sent second, leaving the shell on the older view with nothing left to correct it. Its own
/// lock rather than `SESSION` held longer, because what it covers includes socket writes to
/// bridges. Always taken before `SESSION`, never while holding it.
static PUBLISHING: Mutex<()> = Mutex::new(());

/// Puts this process back where it was before any of it started.
///
/// One session per process, whatever number of windows it shows, is the arrangement everything
/// above is written against, and a global is the honest expression of it - but a test binary is
/// a process too, and one that could not start over was a binary that could hold one test. That is what this is for and the only
/// thing that calls it (`crate::testing`).
///
/// **Every process-wide thing this crate holds belongs here.** The statics above are settings a
/// shell hands over once at startup, and one left behind is the last test's answer arriving in
/// the next one's window - a state path, so a test writes over another's file; bindings, so a
/// chord means what somebody else configured. There is no compiler check for that, so adding a
/// static above means adding a line here, and the way it fails otherwise is a test that passes
/// alone and not in company.
///
/// Dropping the session is the whole teardown: a `Backend` owns its follower, its ssh
/// master and its panes' sockets, and dropping one ends the threads behind all three. So this
/// is the shutdown path that already existed, called deliberately rather than at exit.
pub(crate) fn treat_as_before_spanning(daemon: &str) {
    poison::lock(&SESSION, "session").before_spanning.insert(DaemonId::new(daemon));
}

pub(crate) fn refuse_next_tree_write_to(daemon: &str) {
    poison::lock(&SESSION, "session").refusing_tree_writes.insert(DaemonId::new(daemon));
}

pub(crate) fn read_next_spanning_write_stale() {
    poison::lock(&SESSION, "session").stale_reads += 1;
}

pub(crate) fn reset() {
    // Before the session is replaced, so an attach still under way sees it belongs to the old one
    // by the time it could land in the new one.
    {
        let mut attaches = poison::lock(&ATTACHES, "attaches");
        attaches.generation += 1;
        attaches.under_way.clear();
        attaches.failed_once.clear();
        poison::lock(&APPLIED_DAEMONS, "applied-daemons").clear();
    }
    ATTACH_ENDED.notify_all();
    machine_links::reset();
    crate::image_paste::forget();
    let session = std::mem::take(&mut *poison::lock(&SESSION, "session"));
    drop(session);

    crate::presence::forget();
    startup::forget();
    *poison::lock(&SET_GRACE, "grace") = None;
    *poison::lock(&SETTINGS, "daemon-settings") = None;
    problems::forget();
    starting_again::forget();
    poison::lock(&DARK, "dark-panes").clear();

    // Not this file's, and here anyway: what needs resetting is a property of the process
    // rather than of a module, and a caller that had to remember three doors would eventually
    // remember two. The endpoint is given up by asking for nowhere, which is the same path a
    // shell configured with no socket takes.
    watchdog::forget_everything();
    watchdog::unset_deadlines();
    watch::forget_everyone();
    command::listen("");
    ffi::muster_set_event_callback(None);
}

impl Session {
    /// Starts following a daemon, or leaves the one already being followed alone.
    ///
    /// The endpoint and the socket path are both passed because they are different things.
    /// The endpoint is what someone asked for and is what composition writes down; the path
    /// is where this run found it, and is worth nothing to a later one.
    ///
    /// Returns the daemon's connection, for the caller to wait on its first snapshot once it
    /// has let go of the session: the follower applies it on its own thread, and announcing it
    /// takes this lock.
    /// Stops following a daemon that never sent its state, so it holds no panes anybody sees.
    /// The backend comes back to be dropped with the lock released: dropping a follower joins
    /// its thread, which can be part way through connecting.
    fn let_go_of(&mut self, daemon: &DaemonId) -> Option<Backend> {
        for window in self.windows.values_mut() {
            window.composition.detach_daemon(daemon);
        }
        // A daemon attached again starts from what it says then, not from this one's absence.
        if self.unreachable_since.remove(daemon).is_some() {
            self.attention.reachable(daemon, true);
        }
        self.banners.detached(daemon);
        self.backends.remove(daemon)
    }

    fn follow(
        &mut self,
        daemon: &Daemon,
        reached: Reached,
    ) -> Result<Option<Arc<muster_daemon_client::follow::Connection>>, String> {
        let id = daemon.id.clone();
        for window in self.windows.values_mut() {
            window.composition.attach_daemon(daemon.clone());
        }
        if self.backends.contains_key(&id) {
            return Ok(None);
        }

        let mirror = Arc::new(Mutex::new(Mirror::new()));
        let reporting = id.clone();
        let follower = Follower::start(
            Following {
                socket: reached.socket_path.clone().into(),
                client: format!("muster {}", env!("CARGO_PKG_VERSION")),
                daemon: id.to_string(),
                remote: reached.remote_host.is_some(),
                runs_core_actions: true,
            },
            Arc::clone(&mirror),
            Arc::new(move |notice| announce(&reporting, notice)),
        )
        .map_err(|error| format!("could not start following {id} ({error})"))?;
        if let Some(settings) = poison::lock(&SETTINGS, "daemon-settings").as_ref() {
            follower.configure(settings);
        }
        // The human is homed on the machine the app runs on (MIP-4, section 11).
        if reached.remote_host.is_none() {
            follower.report_presence_from(crate::presence::source());
        }
        let connection = follower.connection();
        let description = match &reached.remote_host {
            Some(host) => format!("the daemon {id} on {host}"),
            None => format!("the daemon {id}"),
        };
        let channel = Arc::new(DaemonBackend::new(
            Arc::clone(&connection),
            Arc::clone(&mirror),
            Arc::clone(&self.minter),
            pane_environment(
                reached.remote_host.is_none().then(command::listening_at).flatten(),
                reached.far_window.clone(),
                reached.remote_host.is_some(),
            ),
            description.clone(),
        ));
        let images = Arc::new(ImageInput::new(Arc::new(DaemonInput::new(
            Arc::clone(&connection),
            muster_vt::key_code,
            description,
        ))));
        let input: Arc<dyn InputSink> = images.clone();
        self.backends.insert(
            id,
            Backend {
                mirror,
                remote_host: reached.remote_host,
                reverse: reached.reverse,
                started: reached.started,
                socket_path: reached.socket_path,
                channel,
                input,
                images,
                follower,
                start_again: reached.start_again,
            },
        );
        Ok(Some(connection))
    }

    /// Drops the text sizes somebody set on panes a daemon no longer holds.
    ///
    /// Only where the daemon is answering. A mirror that has gone stale is not evidence a pane
    /// is gone - it is a connection nobody is hearing from - and a pane coming back at the
    /// configured size after a blip would have lost a size set on purpose.
    fn forget_what_closed(&mut self) {
        let gone: Vec<PaneKey> = self
            .font_sizes
            .entries()
            .filter(|(pane, _)| {
                // A daemon nothing is following is not evidence either. An entry for one this
                // window is about to attach again is what makes a size survive a relaunch.
                self.backends.get(&pane.daemon).is_some_and(|backend| {
                    let mirror = poison::lock(&backend.mirror, "mirror");
                    mirror.health() == Health::Connected && mirror.pane(&pane.pane).is_none()
                })
            })
            .map(|(pane, _)| pane.clone())
            .collect();
        self.font_sizes.retain(|pane| !gone.contains(pane));
    }

    /// Whether this pane is in a tab one of this process's windows holds.
    fn in_a_held_tab(&self, pane: &PaneKey) -> bool {
        self.backends.get(&pane.daemon).is_some_and(|backend| {
            poison::lock(&backend.mirror, "mirror").pane(&pane.pane).is_some_and(|held| {
                self.windows.values().any(|window| window.composition.holds(&held.tab))
            })
        })
    }

    /// Whether this pane is in a tab no window shows.
    fn hidden(&self, daemon: &DaemonId, pane: &PaneId) -> bool {
        self.backends.get(daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(pane).and_then(|held| mirror.tab(&held.tab)).is_some_and(|tab| tab.hidden)
        })
    }

    /// Whether the daemon still holds this pane.
    ///
    /// Asked of the mirror, which is a daemon's own answer as of the last thing it said, and
    /// so the only place "did this pane close, or did its connection die" is written down.
    fn holds(&self, pane: &PaneKey) -> bool {
        mirrored(&self.backends, pane)
    }

    /// The region a request about a whole tab acts through, or why there is none.
    ///
    /// A tab a closed window holds may still be closed from here, with no region: the daemon does
    /// the closing and the closed window only remembers the tab. A tab an open window holds never
    /// reaches here from a caller, because that window answers it: one in this process by
    /// [`resolve`], one in another by carrying (`forward`).
    fn region_for_tab(
        &self,
        window: WindowId,
        daemon: &DaemonId,
        tab: &TabId,
        closing: bool,
    ) -> Result<Option<RegionId>, Refusal> {
        let window = &self.windows[window];
        if let Some(region) = window.composition.region_of(daemon, tab) {
            return Ok(Some(region));
        }
        let described = self
            .backends
            .get(daemon)
            .is_some_and(|backend| poison::lock(&backend.mirror, "mirror").tab(tab).is_some());
        if closing && described && self.holding.elsewhere(&window.name, tab).is_some() {
            return Ok(None);
        }
        Err(Refusal::Declined(not_showing(daemon)))
    }

    /// Brings composition, and what this process holds open, in line with one daemon.
    fn reconcile(&mut self, daemon: &DaemonId) {
        self.settle_holding(daemon);
        self.part_ways(daemon);
        self.prune(daemon);
        self.open_channels(daemon);
    }

    /// Keeps out of each window's tabs the parts `daemon` holds of them that were taken out while
    /// it could not be reached - by Remove from Tab, or by its leaving the config - and queues
    /// each to be moved into a tab of its own (`spanning::departed`, owner's decision
    /// spanning-tab-departed-machine). Before the composition is reconciled, which would
    /// otherwise take each part back into its tab and put its panes beside their old neighbours.
    fn part_ways(&mut self, daemon: &DaemonId) {
        if !self.holds_spanning_trees(daemon) {
            return;
        }
        let mut found: Vec<Departure> = Vec::new();
        let mut gone = Vec::new();
        {
            let mirrors = self.mirrors();
            let Some(arriving) = mirrors.get(daemon) else { return };
            // Not waiting for a restore to finish: a daemon restores each tab with its panes at
            // once, and the reconcile that sees a restored tab would otherwise take it into its
            // tab before this could ask.
            if arriving.health() != Health::Connected || arriving.stopping() {
                return;
            }
            for (id, window) in self.windows.iter().filter(|(_, window)| !window.is_closed()) {
                let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
                let other_tabs = window
                    .departed_parts
                    .iter()
                    .filter(|(tab, machine)| {
                        machine == daemon && window.composition.tab(tab).is_none()
                    })
                    .map(|(tab, _)| tab);
                for tab_id in window.composition.tabs().map(|tab| &tab.id).chain(other_tabs) {
                    if window.composition.kept_apart(daemon, tab_id) {
                        continue;
                    }
                    let recorded = !window.departed_parts.is_empty()
                        && window.departed_parts.contains(&(tab_id.clone(), daemon.clone()));
                    let Some(layout) = arriving.tab(tab_id).filter(|layout| !layout.hidden) else {
                        if recorded && !arriving.restoring() {
                            gone.push((id, tab_id.clone()));
                        }
                        continue;
                    };
                    let own = layout.root.clone();
                    let floating: Vec<_> = layout
                        .copy
                        .floating
                        .iter()
                        .filter(|float| float.daemon.is_none())
                        .cloned()
                        .collect();
                    let departure = |own, floating, rest_rejoins: bool| Departure {
                        window: id,
                        daemon: daemon.clone(),
                        tab: tab_id.clone(),
                        label: layout.label.clone(),
                        own,
                        floating,
                        rest_rejoins,
                    };
                    if recorded {
                        found.push(departure(own, floating, false));
                        continue;
                    }
                    let holds: BTreeSet<PaneId> =
                        arriving.panes_in_tab(tab_id).map(|pane| pane.id.clone()).collect();
                    // A part already in the tab - a region the saved arrangement reopened - is
                    // asked only about the panes this window removed.
                    if let Some(tab) = window.composition.tab(tab_id)
                        && !tab.daemons().any(|part| part == daemon)
                    {
                        let part = spanning::Part {
                            daemon: daemon.clone(),
                            copy: layout.copy.clone(),
                            zoomed: layout.copy_zoomed.clone(),
                            generation: layout.layout_generation,
                            local_float_revision: layout.local_float_revision,
                            holds: holds.clone(),
                            weight: 1.0,
                            writable: true,
                            supports_floats: self.supports_floats(daemon),
                        };
                        let (others, _) =
                            spanning::parts_of(tab, mirror, |_| true, |_| false, |_| false);
                        if spanning::departed(&part, &others) {
                            found.push(departure(own, floating, false));
                            continue;
                        }
                    }
                    let removed: BTreeSet<PaneId> = holds
                        .into_iter()
                        .filter(|pane| window.removed.contains(&(tab_id.clone(), pane.clone())))
                        .collect();
                    let own = own.as_ref().and_then(|own| only(own, &removed));
                    let floating: Vec<_> = floating
                        .into_iter()
                        .filter(|float| removed.contains(&float.pane))
                        .collect();
                    if own.is_some() || !floating.is_empty() {
                        found.push(departure(own, floating, true));
                    }
                }
            }
        }
        for (window, tab) in gone {
            self.windows[window].departed_parts.remove(&(tab, daemon.clone()));
        }
        for departure in found {
            self.queue_departure(departure);
        }
    }

    fn queue_departure(&mut self, departure: Departure) {
        let window = &mut self.windows[departure.window];
        if window.composition.keep_apart(&departure.daemon, &departure.tab) {
            log::info(
                "tab.part.departed",
                fields! {
                    "window" => window.name.to_string(),
                    "daemon" => departure.daemon.to_string(),
                    "tab" => departure.tab.to_string(),
                },
            );
            self.departing.push(departure);
        }
    }

    /// Takes the tabs on this machine that nobody holds, if they are one of this process's
    /// windows' to take, and tells each window's composition which of the machine's tabs are its.
    ///
    /// Before the window has opened this takes nothing when there is a shared record, because
    /// the window has not said it exists and so is never the one a tab joins. Saying so asks again
    /// ([`take_what_nobody_holds`]), and so does coming to the front.
    ///
    /// Says whether it took anything.
    fn settle_holding(&mut self, daemon: &DaemonId) -> bool {
        // A hidden tab is no window's, so none takes it and the record never names it.
        let described: Vec<TabId> = {
            let Some(backend) = self.backends.get(daemon) else { return false };
            poison::lock(&backend.mirror, "mirror")
                .tabs()
                .filter(|tab| !tab.hidden)
                .map(|tab| tab.id.clone())
                .collect()
        };
        // Here rather than at each place a daemon is attached or let go, because every one of
        // them reconciles next. Compared first, so the ordinary reconcile writes nothing.
        let followed = self.followed_or_attaching();
        if !self.holding.follows_exactly(followed.iter()) {
            self.holding.follow(followed);
        }
        let taken = self.holding.take_unheld(daemon, &described);
        for window in self.windows.values_mut().filter(|window| !window.is_closed()) {
            for tab in &described {
                if self.holding.holds(&window.name, tab) {
                    window.composition.hold(tab.clone());
                }
            }
        }
        !taken.is_empty()
    }

    /// The configured daemons with no mirror: still on their way, or given up on. A tab spanning
    /// one of them draws its panes unreachable in their places, where Remove from Tab can reach
    /// them.
    fn attaching(&self) -> BTreeSet<DaemonId> {
        let mut attaching: BTreeSet<DaemonId> = poison::lock(&APPLIED_DAEMONS, "applied-daemons")
            .iter()
            .map(|daemon| daemon.id.clone())
            .collect();
        attaching.extend(poison::lock(&ATTACHES, "attaches").under_way.iter().cloned());
        attaching.retain(|daemon| !self.backends.contains_key(daemon));
        attaching
    }

    /// Every daemon this process follows, and every configured one still on its way: the machines
    /// the record says its windows follow. A daemon being reached over ssh is one this window
    /// will show, and leaving it out would let the record give its tabs away.
    fn followed_or_attaching(&self) -> BTreeSet<DaemonId> {
        let mut daemons: BTreeSet<DaemonId> = self.backends.keys().cloned().collect();
        daemons.extend(poison::lock(&ATTACHES, "attaches").under_way.iter().cloned());
        daemons
    }

    /// Lets go of what this daemon no longer holds.
    ///
    /// Regions whose tab is gone, and the channels of panes that are gone with them - each one
    /// owns a bound socket and the thread waiting on it, so a window whose panes come and go
    /// all day would otherwise collect both, and neither shows up as anything but a process
    /// that grows.
    fn prune(&mut self, daemon: &DaemonId) {
        let Some(backend) = self.backends.get(daemon) else { return };
        let mirror = poison::lock(&backend.mirror, "mirror");

        for window in self.windows.values_mut() {
            window.composition.reconcile(daemon, &mirror);
        }
        let attached = self.panes.entry(daemon.clone()).or_default();
        attached.retain(|pane, _| {
            let held = mirror.pane(pane);
            if held.is_some_and(|held| mirror.tab(&held.tab).is_some_and(|tab| tab.hidden)) {
                watchdog::hidden(&PaneKey::new(daemon, pane));
            }
            let held = held.is_some();
            if !held {
                // Before the channel is dropped, so that an error about a pane that never
                // became typeable goes with the pane rather than outliving it in the roster,
                // naming something nobody can look at any more.
                let key = PaneKey::new(daemon, pane);
                watchdog::closed(&key);
                // And nothing is owed about its bridge either. A window whose panes come and
                // go all day would otherwise accumulate one entry per pane it ever held.
                poison::lock(&DARK, "dark-panes").remove(&key);
            }
            held
        });
        // What was tried for a pane goes with the pane. A pane closed from another client
        // never reports a bridge exiting, so without this the map keeps a row for every pane
        // the window has ever held.
        self.respawns.retain(|pane| &pane.daemon != daemon || mirror.pane(&pane.pane).is_some());
    }

    /// Opens a channel for every pane this daemon has on screen and does not already have one.
    ///
    /// A channel per pane in every region this daemon shows, not only the one the keyboard is
    /// on: the view names a socket for each leaf and a shell renders a surface per leaf, so a
    /// pane the daemon added is one Muster has to be ready to be typed into before anyone
    /// looks at it.
    ///
    /// On screen means the tree the view will publish, narrowed through the same
    /// [`zoom_filling`] the view narrows with, and not every leaf the tab's tree names. A
    /// zoomed region draws one pane, so binding a socket for each of the others leaves sockets
    /// nothing will ever dial - and five seconds later the typeable watch reports each of them
    /// as a pane swallowing keystrokes. They were fine; nothing was drawing them. An alarm on
    /// a healthy window is what teaches somebody to ignore the alarm that matters, and this
    /// one fired on every launch onto a zoomed tab.
    ///
    /// Nothing is closed here for a pane that stops showing. A hidden pane's surface is parked
    /// rather than released, so its bridge is still dialed into the socket it has, and taking
    /// that socket away would be taking the keyboard from a pane one keystroke can bring back.
    ///
    /// Called from `publish`, which is what makes it a rule rather than a step somebody has to
    /// remember. Every path that changes what is on screen ends in a publish, and a view naming
    /// a pane with no socket is a pane a shell must not build a surface for - so it renders
    /// blank until something else republishes, which in one shipped case was nothing at all.
    fn open_channels(&mut self, daemon: &DaemonId) {
        // In two passes, because opening a channel needs the whole session and reading the
        // mirror borrows one daemon out of it. Nothing can change in between: the caller
        // holds the session across both.
        let wanted: Vec<PaneId> = {
            let Some(backend) = self.backends.get(daemon) else { return };
            let mirror = poison::lock(&backend.mirror, "mirror");
            let attached = self.panes.entry(daemon.clone()).or_default();

            // Every window's, since a pane is drawn by whichever window holds its tab.
            let mut wanted: Vec<PaneId> = Vec::new();
            for window in self.windows.values().filter(|window| !window.is_closed()) {
                let showing = window.composition.showing().cloned();
                wanted.extend(
                    window
                        .composition
                        .regions()
                        .filter(|region| &region.daemon == daemon)
                        .filter_map(|region| Some((region, mirror.tab(showing.as_ref()?)?)))
                        .flat_map(|(region, layout)| {
                            let mut shown = match zoom_filling(region, Some(layout)) {
                                Some(filling) => vec![filling],
                                None => layout
                                    .root
                                    .iter()
                                    .flat_map(LayoutNode::panes)
                                    .cloned()
                                    .collect(),
                            };
                            shown.extend(
                                layout
                                    .copy
                                    .floating
                                    .iter()
                                    .filter(|float| float.daemon.is_none() && !float.minimized)
                                    .map(|float| float.pane.clone()),
                            );
                            shown
                        })
                        .filter(|pane| {
                            !attached.contains_key(pane)
                                && mirror
                                    .pane(pane)
                                    .is_some_and(muster_core::mirror::Pane::has_terminal)
                        }),
                );
            }
            wanted
        };

        for pane in wanted {
            if let Err(refusal) = self.open_channel(daemon, &pane) {
                // Logged rather than returned: nothing called this to attach that pane, and
                // the pane still renders. What it costs is that one pane's keyboard, so the
                // line has to name it.
                log::error(
                    "pane.channel.unavailable",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "pane" => pane.to_string(),
                        "detail" => refusal.clone(),
                        "impact" => "this pane renders and ignores the keyboard; every other \
                                     pane in the window is unaffected",
                    },
                );
            }
        }
    }

    /// Binds a pane's socket and builds its input path.
    ///
    /// The socket is bound before this returns, and so before the shell is told about the
    /// pane it belongs to - which is what stops a bridge losing a race against its own
    /// listener.
    fn open_channel(&mut self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        self.require_terminal(daemon, pane)?;
        if self.panes.get(daemon).is_some_and(|held| held.contains_key(pane)) {
            return Ok(());
        }
        let backend = self.backends.get(daemon).ok_or_else(|| {
            format!(
                "the daemon {daemon} is not being followed, so there is nowhere to send \
                 this pane's input. This is a bug in the core rather than a state to \
                 recover from: a channel is only ever opened for a daemon already \
                 attached."
            )
        })?;
        let sink = Arc::clone(&backend.input);
        let path = self.next_socket_path();
        let attached = PaneKey::new(daemon, pane);
        let stopped = attached.clone();
        let painting = attached.clone();
        let asked = attached.clone();
        let link = PaneLink::bind(
            path,
            Reports {
                attached: Box::new(move || typeable(&attached.daemon, &attached.pane)),
                exited: Box::new(move |ended| bridge_ended(&stopped, &ended)),
                painted: Box::new(move || watchdog::painted(&painting)),
            },
        )
        .map_err(|error| {
            format!(
                "could not bind the socket this pane's bridge reports on ({error}). Usual \
                 causes: a full or read-only temporary directory."
            )
        })?;

        self.panes.entry(daemon.clone()).or_default().insert(
            pane.clone(),
            Arc::new(AttachedPane {
                input: PaneInput::new(pane.clone(), sink, &pane_input())
                    // Hung on the input path rather than on its call sites: something reached
                    // this pane, so output is owed and the window can tell a pane that stopped
                    // painting from one whose agent has nothing to say (kan a_2LMRCug0P).
                    .delivering_to(Arc::new(move || watchdog::typed(&asked))),
                link: Arc::new(link),
            }),
        );
        // The socket is bound and the shell has not been told about it yet, so this is the
        // earliest moment the wait for a bridge can be said to have started.
        watchdog::opened(PaneKey::new(daemon, pane));
        Ok(())
    }

    fn channel(&self, daemon: &DaemonId, pane: &PaneId) -> Option<&Arc<AttachedPane>> {
        self.panes.get(daemon)?.get(pane)
    }

    fn require_terminal(&self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        if let Some(backend) = self.backends.get(daemon) {
            let mirror = poison::lock(&backend.mirror, "mirror");
            if let Some(record) = mirror.pane(pane) {
                return record.require_terminal();
            }
        }
        Ok(())
    }

    /// What one daemon's mirror says a pane's agent is doing.
    ///
    /// Scoped to the daemon the key names rather than searched, like every other lookup here.
    fn agent_state(&self, pane: &PaneKey) -> Option<AgentState> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let record = mirror.pane(&pane.pane)?;
        record.has_terminal().then(|| record.state())
    }

    /// When its daemon says the pane's agent entered the state it is in.
    fn state_since(&self, pane: &PaneKey) -> Option<u64> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        mirror.pane(&pane.pane)?.state_since_ms
    }

    /// One pane's agent as this window paints it, if its daemon holds the pane.
    fn agent(&self, key: &PaneKey) -> Option<PaneAgent> {
        let mirror = poison::lock(&self.backends.get(&key.daemon)?.mirror, "mirror");
        mirror
            .pane(&key.pane)
            .filter(|pane| pane.has_terminal())
            .map(|pane| self.presented(key, pane, mirror.progress(&pane.id)))
    }

    /// The harness a pane's daemon recognized in it, if it recognized one.
    fn recognized_agent(&self, pane: &PaneKey) -> Option<String> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        mirror.pane(&pane.pane)?.agent.clone()
    }

    /// The program a pane's daemon says has stopped reading its input, if one has.
    fn not_reading(&self, pane: &PaneKey) -> Option<muster_core::painting::Reader> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let record = mirror.pane(&pane.pane)?;
        let unread = record.unread_input.as_ref()?;
        Some(muster_core::painting::Reader {
            program: unread.program.clone(),
            pid: unread.pid,
            bytes: unread.bytes,
            resumes: record.resume.is_some(),
        })
    }

    /// Whether the person is told nothing about a pane: its daemon says it is quiet, and, for a
    /// helper, its maker can be reached to hear from it instead. A helper whose maker's machine
    /// is not answering asks the person as if it were not quiet (MIP-7, section 4).
    fn quiet(&self, pane: &PaneKey) -> bool {
        let Some(backend) = self.backends.get(&pane.daemon) else { return false };
        let (quiet, maker) = {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let Some(record) = mirror.pane(&pane.pane) else { return false };
            (record.quiet, record.maker.clone().filter(|_| !record.maker_closed))
        };
        let maker = match maker {
            None => MakerHearing::None,
            Some(maker) if self.out_of_reach(&maker) || self.agentless(&maker) => {
                MakerHearing::CannotHear
            }
            Some(_) => MakerHearing::Hears,
        };
        quiet_in_effect(quiet, maker)
    }

    /// Whether a pane this window can see holds no agent, so nothing there hears what its
    /// helpers need. A pane in no mirror may hold one.
    fn agentless(&self, pane: &PaneId) -> bool {
        self.backends.values().any(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror
                .pane(pane)
                .is_some_and(|record| record.agent.as_deref().is_none_or(str::is_empty))
        })
    }

    /// Records whether `pane` holds an agent now, and says whether that changed.
    fn agent_came_or_went(&mut self, pane: &PaneId) -> bool {
        if self.agentless(pane) {
            self.seen_agentless.insert(pane.clone())
        } else {
            self.seen_agentless.remove(pane)
        }
    }

    /// Whether a pane is on a machine that has stopped answering: one that holds it, or, when
    /// none this window can see does, any machine at all, since it may be there.
    fn out_of_reach(&self, pane: &PaneId) -> bool {
        let holder = self
            .backends
            .iter()
            .find(|(_, backend)| poison::lock(&backend.mirror, "mirror").pane(pane).is_some());
        match holder {
            Some((daemon, _)) => self.unreachable_since.contains_key(daemon),
            None => !self.unreachable_since.is_empty(),
        }
    }

    /// Every helper on any machine, whose quiet may turn on whether its maker can be reached.
    fn helpers(&self) -> Vec<PaneKey> {
        let mut helpers = Vec::new();
        for (daemon, backend) in &self.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            helpers.extend(
                mirror
                    .panes()
                    .filter(|pane| pane.maker.is_some())
                    .map(|pane| PaneKey::new(daemon, &pane.id)),
            );
        }
        helpers
    }

    /// Whether a pane's daemon says its agent finished and nobody has seen it since.
    fn finished_unseen(&self, pane: &PaneKey) -> bool {
        self.backends.get(&pane.daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(&pane.pane).is_some_and(|record| record.finished_unseen)
        })
    }

    /// The attached panes to tell they gained or lost focus, held so that telling them can wait
    /// until this lock is let go. A pane no longer attached has nobody left to tell.
    fn focus_reports(&self, told: Vec<(PaneKey, bool)>) -> Vec<(Arc<AttachedPane>, bool)> {
        told.into_iter()
            .filter_map(|(pane, focused)| {
                Some((Arc::clone(self.panes.get(&pane.daemon)?.get(&pane.pane)?), focused))
            })
            .collect()
    }

    /// Hands attention a pane's record as its daemon now has it, and tells the daemon when the
    /// pane finished in front of somebody.
    fn observe(&mut self, pane: &PaneKey) -> Option<Attend> {
        let state = self.agent_state(pane)?;
        let since_ms = self.state_since(pane);
        let observed = self.attention.observed(pane, state, self.finished_unseen(pane), since_ms);
        if observed.reported {
            self.report_seen(std::slice::from_ref(pane));
        }
        observed.attend
    }

    /// Tells each daemon which of its finished panes this window has just shown somebody, so
    /// that it clears them for every window (`muster_core::attention`).
    ///
    /// Queued to each connection's writer rather than waited on, so it is safe under the
    /// session's lock. One that finds its daemon disconnected is not held: the window reports
    /// what it is showing again when the daemon comes back.
    fn report_seen(&self, panes: &[PaneKey]) {
        let mut by_daemon: BTreeMap<&DaemonId, Vec<PaneId>> = BTreeMap::new();
        for pane in panes {
            by_daemon.entry(&pane.daemon).or_default().push(pane.pane.clone());
        }
        for (daemon, panes) in by_daemon {
            let keys: Vec<PaneKey> = panes.iter().map(|pane| PaneKey::new(daemon, pane)).collect();
            let sent = self
                .backends
                .get(daemon)
                .is_some_and(|backend| backend.follower.seen(&panes, move || seen_refused(&keys)));
            log::info(
                "attention.seen",
                fields! {
                    "daemon" => daemon.to_string(),
                    "panes" => panes.iter().map(PaneId::as_str).collect::<Vec<&str>>().join(","),
                    "sent" => sent,
                },
            );
        }
    }

    /// Tells the group's daemon the human has read it. Queued rather than waited on, so it is
    /// safe under the session's lock, like [`Session::report_seen`]; one that finds its daemon
    /// disconnected is not held, since what waits is said again when it comes back.
    fn read_as_human(&self, group: &GroupKey) {
        let sent = self
            .backends
            .get(&group.daemon)
            .is_some_and(|backend| backend.follower.read_as_human(&group.group));
        log::info(
            "attention.message.read",
            fields! {
                "daemon" => group.daemon.to_string(),
                "group" => group.group.clone(),
                "sent" => sent,
            },
        );
    }

    /// One pane's agent as this window paints it, from what its daemon said: `waiting` for an
    /// idle agent waiting on its own work, and `done` laid over a finish nobody has seen.
    ///
    /// And `unreachable` over all of it while its daemon does not answer, with what it would
    /// otherwise read kept as `last_state`: a guess about the present is labeled as one, so a
    /// rebooted devenv's agents do not go on reading `idle` and `blocked` for days.
    fn presented(
        &self,
        key: &PaneKey,
        pane: &muster_core::mirror::Pane,
        progress: Option<Progress>,
    ) -> PaneAgent {
        let activity = pane.presented_state();
        let state = self.attention.presented(key, activity);
        let since_ms = pane
            .state_since_ms
            .map(|since| i64::try_from(since).unwrap_or(i64::MAX))
            .or_else(|| self.state_since.get(key).copied())
            .unwrap_or_default();
        let (state, since_ms, last_state) = match self.unreachable_since.get(&key.daemon) {
            Some(since) => (AgentState::Unreachable, *since, Some(state)),
            None => (state, since_ms, None),
        };
        let watch_state = if state == AgentState::Unreachable {
            state
        } else if pane.finished_unseen && matches!(activity, AgentState::Idle | AgentState::Unknown)
        {
            AgentState::Done
        } else {
            activity
        };
        let mut episodes = pane.episodes.clone();
        if state == AgentState::Unreachable {
            episodes.in_reach = Some(false);
            episodes.pending.clear();
            episodes.rest = None;
            episodes.block = None;
            episodes.wait = None;
        }
        PaneAgent {
            episodes,
            pane: key.clone(),
            has_agent: pane.agent.is_some(),
            state,
            watch_state,
            last_state,
            since_ms,
            state_source: if state == AgentState::Unreachable { "link" } else { pane.state_source },
            program_status: pane.program_status.clone(),
            decorations: pane.decorations.clone(),
            reported: pane.reported,
            unreadable: pane.unreadable,
            prompt_covered_by: if state == AgentState::Unreachable {
                None
            } else {
                pane.prompt_covered_by.clone()
            },
            wake_held: pane.wake_held.clone().filter(|_| state != AgentState::Unreachable),
            facts: pane.facts.clone(),
            progress,
            rang: self.attention.has_rung(key),
            adapter: pane.adapter,
            unread_input: pane
                .unread_input
                .clone()
                .filter(|_| state != AgentState::Unreachable)
                .map(Box::new),
            session: pane
                .session
                .clone()
                .map(|id| Box::new(AgentSession { id, resume: pane.resume.clone() })),
            compaction: pane.compaction,
            thresholds: pane.thresholds.clone().map(Box::new),
            clearable: pane.clearable,
            markable_unread: pane.agent.is_some() && state == AgentState::Idle,
            idle_since_ms: (state == AgentState::Idle).then_some(pane.idle_since_ms).flatten(),
            last_input_at_ms: (state != AgentState::Unreachable)
                .then_some(pane.last_input_at_ms)
                .flatten(),
            context_generation: pane.context_generation,
        }
    }

    /// Every pane every followed daemon holds, as this window paints it, daemon by daemon.
    fn agents(&self) -> Vec<PaneAgent> {
        let mut agents = Vec::new();
        for (id, backend) in &self.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            for pane in mirror.panes().filter(|pane| pane.has_terminal()) {
                agents.push(self.presented(
                    &PaneKey::new(id, &pane.id),
                    pane,
                    mirror.progress(&pane.id),
                ));
            }
        }
        agents
    }

    /// What the roster calls `pane`, for an entry in the asking list: its callsign, if it has one,
    /// its label, and what it says it is doing. All empty when no followed daemon holds the pane.
    ///
    /// The subtitle is read only for a pane that is blocked: that is the one card that draws it, and
    /// a title that changed under a pane that is merely done would send the list again for nothing.
    fn names_of(&self, pane: &PaneKey, alert: Alert) -> (String, String, String) {
        let Some(backend) = self.backends.get(&pane.daemon) else { return Default::default() };
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(&pane.pane).map_or_else(Default::default, |held| {
            let label = muster_core::roster::pane_label(held);
            let subtitle = (alert == Alert::Blocked)
                .then(|| muster_core::roster::pane_subtitle(held, &label))
                .flatten()
                .unwrap_or_default();
            (
                held.callsign.clone().filter(|word| !word.is_empty()).unwrap_or_default(),
                label,
                subtitle,
            )
        })
    }

    fn asking_entries(&self, agents: &[PaneAgent]) -> Vec<crate::proto::AskingEntry> {
        self.attention
            .asking()
            .into_iter()
            .map(|(asker, alert)| {
                let raised_at = self.attention.raised_at(&asker).unwrap_or_default();
                match asker {
                    Asker::Pane(pane) => {
                        let (callsign, label, subtitle) = self.names_of(&pane, alert);
                        crate::proto::AskingEntry {
                            daemon_id: pane.daemon.to_string(),
                            pane_id: pane.pane.to_string(),
                            callsign,
                            label,
                            subtitle,
                            alert: alert.as_str().to_string(),
                            since_ms: if alert == Alert::Notified {
                                raised_at
                            } else {
                                agents
                                    .iter()
                                    .find(|agent| agent.pane == pane)
                                    .map_or(0, |agent| agent.since_ms)
                            },
                            ..Default::default()
                        }
                    }
                    Asker::Group(group) => {
                        let preview = self
                            .attention
                            .human_notice(&group)
                            .and_then(|notice| {
                                self.asking_previews
                                    .get(&group)
                                    .filter(|(seq, _)| *seq == notice.last)
                            })
                            .map_or_else(String::new, |(_, text)| text.clone());
                        crate::proto::AskingEntry {
                            daemon_id: group.daemon.to_string(),
                            group: group.group,
                            alert: alert.as_str().to_string(),
                            since_ms: raised_at,
                            preview,
                            ..Default::default()
                        }
                    }
                }
            })
            .collect()
    }

    /// Puts a region onto the tab holding this pane, so that something can show it.
    ///
    /// The mirror is what knows which tab a pane is in, so the lookup is here and the policy
    /// - which region, or a new one - is in the composition record where the rest of it is.
    ///
    /// Refuses by name rather than silently doing nothing. A pane the daemon has never heard
    /// of and a pane that closed while a click was in flight look identical from a sidebar
    /// row, and both leave the keyboard where it was.
    /// The refusal carries its kind, and one of the three is `NotThere` on purpose: a mirror
    /// with no such pane is the same fact a daemon would answer with, reached without a round
    /// trip. Saying so is what lets the caller reword it - a request naming a pane no machine
    /// holds is answered about no machine (`handler::placed`), rather than blaming whichever
    /// one happened to have the keyboard.
    fn surface(
        &mut self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
    ) -> Result<RegionId, Refusal> {
        let tab = {
            let backend = self.backends.get(daemon).ok_or_else(|| {
                Refusal::Declined(format!(
                    "this window is not following a daemon called {daemon}, so there is \
                     nothing to show {pane} in and the keyboard stayed where it was."
                ))
            })?;
            let mirror = poison::lock(&backend.mirror, "mirror");
            let held = mirror.pane(pane).ok_or_else(|| {
                Refusal::NotThere(format!(
                    "{daemon} holds no pane called {pane}, so the keyboard stayed where it \
                     was. Most likely it closed while this was in flight, which an entry in a \
                     list outlives by a moment."
                ))
            })?;
            // `focus` shows a hidden pane before it gets here, so this is a caller that went
            // around it. A region onto a hidden tab would be drawn once and closed by the next
            // reconcile.
            if mirror.tab(&held.tab).is_some_and(|tab| tab.hidden) {
                return Err(Refusal::Declined(format!(
                    "{pane} is hidden, so no window shows it and the keyboard stayed where it \
                     was. `muster pane show --pane {pane} --focus` brings it back."
                )));
            }
            held.tab.clone()
        };
        // Another window's tab stays in that window. Surfacing it here would take its terminals
        // from the window showing them, which is the failure kan a_2Mhi0EZlv was raised for.
        let me = &self.windows[window].name;
        if !self.holding.holds(me, &tab) {
            if let Some(holder) = self.holding.elsewhere(me, &tab) {
                return Err(taken_elsewhere(pane, &tab, &holder.name));
            }
            // Kept under the hold, which reads the record afresh: this window's copy may be a
            // moment behind another window taking the tab.
            self.holding.keep(me, std::slice::from_ref(&tab));
            if let Some(holder) = self.holding.elsewhere(me, &tab) {
                return Err(taken_elsewhere(pane, &tab, &holder.name));
            }
        }
        self.windows[window].composition.surface(daemon, &tab).ok_or_else(|| {
            Refusal::Declined(format!(
                "{daemon} is followed but not attached to this window's composition, so no \
                 region could be opened onto {pane}."
            ))
        })
    }

    /// What this window is showing, right now.
    ///
    /// Every daemon's mirror is locked for the length of it, in the map's own order. That
    /// order is what makes it safe: the only other path taking two of these locks takes them
    /// one at a time and lets go of the mirror before it asks for the session.
    fn view(&self, window: WindowId) -> View {
        let mirrors = self.mirrors();
        self.view_with(window, &mirrors)
    }

    /// Whether `machine` speaks a protocol that keeps a tab's whole tree, other machines' panes
    /// included (MIP-8), so a window may write one to it.
    fn holds_spanning_trees(&self, machine: &DaemonId) -> bool {
        !self.before_spanning.contains(machine)
            && self
                .backends
                .get(machine)
                .and_then(|backend| backend.follower.connection().control())
                .is_some_and(|control| {
                    muster_daemon_proto::version::too_old(
                        machine.as_str(),
                        control.welcome().protocol.as_ref(),
                        muster_daemon_proto::version::SPANNING,
                        "hold a tab spanning machines",
                        "written",
                    )
                    .is_none()
                })
    }

    fn supports_floats(&self, machine: &DaemonId) -> bool {
        let protocol = self
            .backends
            .get(machine)
            .and_then(|backend| backend.follower.connection().last_protocol());
        muster_daemon_proto::version::too_old(
            machine.as_str(),
            protocol.as_ref(),
            muster_daemon_proto::version::FLOATING_PANES,
            "arrange floating panes",
            "used",
        )
        .is_none()
            && protocol.is_some()
    }

    /// Why a pane `carrier` runs cannot be put into `tab` as a place in its one tree, or `None`
    /// when it can: the carrier has to answer and keep such a tree, and so does every part of the
    /// tab that answers. A part whose machine is unreachable does not stand in the way, since only
    /// the parts that answer are written (MIP-8, section 6).
    fn tree_cannot_place(
        &self,
        window: WindowId,
        tab: &TabId,
        carrier: &DaemonId,
    ) -> Option<String> {
        let answers = |machine: &DaemonId| {
            self.backends
                .get(machine)
                .is_some_and(|backend| backend.follower.connection().control().is_some())
        };
        if !answers(carrier) {
            return Some(format!(
                "{carrier} is not answering, and putting one of its panes there needs it to act"
            ));
        }
        let too_old = |machine: &DaemonId| {
            format!(
                "{machine} runs a muster-daemon older than this Muster, which cannot keep a tab \
                 holding another machine's panes; restarting that daemon on this version's build \
                 lets it"
            )
        };
        if !self.holds_spanning_trees(carrier) {
            return Some(too_old(carrier));
        }
        let held = self.windows[window].composition.tab(tab)?;
        held.daemons()
            .find(|machine| answers(machine) && !self.holds_spanning_trees(machine))
            .map(too_old)
    }

    /// Every followed daemon's mirror, locked in the map's own order - the order that makes
    /// holding several at once safe (`view`).
    fn mirrors(&self) -> BTreeMap<&DaemonId, MutexGuard<'_, Mirror>> {
        self.backends
            .iter()
            .map(|(id, backend)| (id, poison::lock(&backend.mirror, "mirror")))
            .collect()
    }

    /// [`Session::view`] from mirrors the caller already holds, so a publish over every window
    /// locks each mirror once rather than once per window.
    fn view_with(
        &self,
        window: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> View {
        let attaching = self.attaching();
        View::of(
            &self.windows[window].composition,
            |daemon| mirrors.get(daemon).map(|held| &**held),
            |daemon| attaching.contains(daemon),
            |daemon| self.daemon_socket(daemon),
            |daemon| self.remote(daemon),
            |daemon, pane| self.view_pane(window, daemon, pane, mirrors),
        )
    }

    /// How every tab this window holds is arranged, in tab order, shown or not
    /// ([`View::arranged`]).
    fn arranged(&self, window: WindowId) -> Vec<View> {
        let mirrors = self.mirrors();
        let attaching = self.attaching();
        let composition = &self.windows[window].composition;
        composition
            .tabs()
            .filter_map(|tab| {
                View::arranged(
                    composition,
                    &tab.id,
                    |daemon| mirrors.get(daemon).map(|held| &**held),
                    |daemon| attaching.contains(daemon),
                    |daemon| self.daemon_socket(daemon),
                    |daemon| self.remote(daemon),
                    |daemon, pane| self.view_pane(window, daemon, pane, &mirrors),
                )
            })
            .collect()
    }

    fn daemon_socket(&self, daemon: &DaemonId) -> Option<String> {
        Some(self.backends.get(daemon)?.socket_path.clone())
    }

    fn remote(&self, daemon: &DaemonId) -> bool {
        self.backends.get(daemon).is_some_and(|backend| backend.remote_host.is_some())
    }

    fn view_pane(
        &self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> ViewPane {
        let key = PaneKey::new(daemon, pane);
        let offset = self.font_sizes.offset(&key);
        let record = mirrors.get(daemon).and_then(|mirror| mirror.pane(pane));
        if let Some(record) = record {
            if let Some(target) = record.kind.conversation() {
                let group = conversation::route_for_pane(
                    mirrors,
                    target,
                    &key,
                    &self.windows[window].conversations,
                );
                return ViewPane::for_conversation(pane.clone(), conversation_group(group, target));
            }
            if let Some(canvas) = record.kind.canvas() {
                return ViewPane::for_canvas(pane.clone(), canvas.info.clone(), offset);
            }
        }
        ViewPane {
            id: pane.clone(),
            canvas: None,
            conversation: None,
            link_socket_path: self
                .channel(daemon, pane)
                .filter(|_| record.is_none_or(muster_core::mirror::backend::Pane::has_terminal))
                .map(|held| held.link_path().to_string()),
            font_size_offset: offset,
            bridge_restarts: self.bridge_restarts(window, &key),
        }
    }

    /// How many times `window` has replaced this pane's bridge (`Window::bridge_baselines`).
    fn bridge_restarts(&self, window: WindowId, key: &PaneKey) -> u32 {
        let baseline = self.windows[window].bridge_baselines.get(key).copied().unwrap_or(0);
        self.respawns.restarts(key).saturating_sub(baseline)
    }

    /// Gives each open window's newly arrived panes a baseline, and drops the baselines of panes
    /// it no longer holds, so one that comes back later starts afresh.
    ///
    /// Before any view is built, because a view reports against the baseline, and on every
    /// publish, because a pane arrives in a window more ways than one: its tab moved here, it was
    /// dragged into one of this window's tabs, or the window opened onto it.
    fn rebase_bridge_counts(&mut self) {
        let held: Vec<(WindowId, BTreeSet<PaneKey>)> = {
            let mirrors = self.mirrors();
            self.windows
                .iter()
                .filter(|(_, window)| window.is_open())
                .map(|(id, window)| {
                    let tabs: BTreeSet<&TabId> =
                        window.composition.tabs().map(|tab| &tab.id).collect();
                    let panes = mirrors
                        .iter()
                        .flat_map(|(daemon, mirror)| {
                            mirror
                                .panes()
                                .filter(|pane| tabs.contains(&pane.tab))
                                .map(|pane| PaneKey::new(daemon, &pane.id))
                        })
                        .collect();
                    (id, panes)
                })
                .collect()
        };
        for (window, panes) in held {
            let baselines: Vec<(PaneKey, u32)> = panes
                .iter()
                .filter(|key| !self.windows[window].bridge_baselines.contains_key(*key))
                .map(|key| (key.clone(), self.respawns.restarts(key)))
                .collect();
            let held = &mut self.windows[window].bridge_baselines;
            held.retain(|key, _| panes.contains(key));
            held.extend(baselines);
        }
    }

    /// Everything the attached daemons hold, and which of it is on screen.
    ///
    /// Takes the view rather than recomputing what is visible, so the two answers cannot
    /// disagree - a row marked hidden while its surface is on screen is the sidebar being
    /// wrong about the window beside it.
    ///
    /// Locks every mirror for the length of it, in the map's own order, on the same terms as
    /// [`Session::view`].
    fn roster(&self, window: WindowId, view: &View) -> Roster {
        let mirrors = self.mirrors();
        self.roster_with(window, view, &mirrors)
    }

    /// [`Session::roster`] from mirrors the caller already holds, as [`Session::view_with`].
    fn roster_with(
        &self,
        window: WindowId,
        view: &View,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Roster {
        let mut roster = Roster::of(
            &self.windows[window].composition,
            |daemon| mirrors.get(daemon).map(|held| &**held),
            view.showing(),
        );
        for tab in &mut roster.tabs {
            tab.folded = self.windows[window].presentation.folded_tabs.contains(&tab.id);
        }
        roster
    }

    /// Every other window the record knows, with a roster of the tabs each holds.
    fn other_windows(
        &self,
        me: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Vec<(HeldWindow, Roster)> {
        let me = &self.windows[me];
        let holders = self.holding.holders();
        holders
            .windows()
            .filter(|window| window.name != me.name)
            .map(|window| {
                let theirs = self.held_composition(window, me, mirrors);
                let roster = Roster::of(
                    &theirs,
                    |daemon| mirrors.get(daemon).map(|held| &**held),
                    &BTreeSet::new(),
                );
                (window.clone(), roster)
            })
            .collect()
    }

    /// Another window's tabs, in a composition of their own laid out as its record says.
    ///
    /// Built as that window would build them on reopening, so a tab is described and drawn the
    /// same way here as in the window that has it: the same labels and pane order, and each
    /// machine's part in the order and at the width its file gives. A file that does not read
    /// leaves the parts as a reconcile opens them, which is equal widths.
    fn held_composition(
        &self,
        window: &HeldWindow,
        me: &Window,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Composition {
        let mut theirs = Composition::new();
        for daemon in me.composition.daemons() {
            theirs.attach_daemon(daemon.clone());
        }
        for tab in self.holding.holders().held_by(&window.name) {
            theirs.hold(tab.clone());
        }
        for (daemon, mirror) in mirrors {
            theirs.reconcile(daemon, mirror);
        }
        if let Some(saved) = (!window.arrangement.is_empty())
            .then(|| another_windows_arrangement(&window.arrangement))
            .flatten()
        {
            theirs.lay_out_like(&saved);
        }
        theirs
    }

    /// How every tab a closed window holds is arranged ([`Session::held_composition`]).
    ///
    /// No pane in it has a bridge or a font size of its own here, because nothing draws it.
    fn arranged_closed(&self, window: &HeldWindow, me: WindowId) -> Vec<View> {
        let mirrors = self.mirrors();
        let composition = self.held_composition(window, &self.windows[me], &mirrors);
        let attaching = self.attaching();
        composition
            .tabs()
            .filter_map(|tab| {
                View::arranged(
                    &composition,
                    &tab.id,
                    |daemon| mirrors.get(daemon).map(|held| &**held),
                    |daemon| attaching.contains(daemon),
                    |daemon| self.daemon_socket(daemon),
                    |daemon| self.remote(daemon),
                    |daemon, pane| {
                        if let Some(record) = mirrors.get(daemon).and_then(|m| m.pane(pane)) {
                            if let Some(target) = record.kind.conversation() {
                                return ViewPane::for_conversation(
                                    pane.clone(),
                                    conversation_group(
                                        conversation::route(&mirrors, target),
                                        target,
                                    ),
                                );
                            }
                            if let Some(canvas) = record.kind.canvas() {
                                return ViewPane::for_canvas(pane.clone(), canvas.info.clone(), 0);
                            }
                        }
                        ViewPane {
                            id: pane.clone(),
                            canvas: None,
                            conversation: None,
                            link_socket_path: None,
                            font_size_offset: 0,
                            bridge_restarts: 0,
                        }
                    },
                )
            })
            .collect()
    }

    /// What ⌘1 to ⌘9 name at this moment.
    ///
    /// The armed tab is this session's and the rest is [`Numbering::of`]'s, so that the corpus
    /// is exercising the same function the window runs on rather than a second copy of the same
    /// reasoning.
    fn numbering(&self, window: WindowId, roster: &Roster) -> Numbering {
        Numbering::of(self.windows[window].armed.as_ref(), roster)
    }

    /// The pane this window's keyboard feeds.
    ///
    /// Handed back behind an `Arc` so the caller can let go of this lock before it sends
    /// anything. A send can be a round trip to a daemon, and holding the session across one
    /// would stall every event arriving from every other daemon behind a wedged one.
    fn keyboard_pane(&self, window: WindowId) -> Option<Arc<AttachedPane>> {
        let region = self.windows[window].composition.focused_region()?;
        self.panes.get(&region.daemon)?.get(region.pane.as_ref()?).map(Arc::clone)
    }

    /// Which region would draw this pane, whether or not its tab is the one on screen.
    ///
    /// Scoped to the daemon the key names rather than searched across all of them, like every
    /// other lookup here.
    ///
    /// A pane in a tab the window is not showing still has one, and that is the whole of what
    /// this answers now that a window shows one tab at a time: every pane but the handful on
    /// screen is in a background tab, and a rule that refused them would refuse going to a pane
    /// that finished unseen - which is the feature. `None` means the window holds no tab with
    /// this pane in it at all, which is a pane in a session it is not attached to.
    fn region_holding(
        &self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
    ) -> Option<RegionId> {
        let backend = self.backends.get(daemon)?;
        let held = poison::lock(&backend.mirror, "mirror");
        let tab = held.pane(pane)?.tab.clone();
        self.windows[window].composition.region_of(daemon, &tab)
    }

    /// Where a window's keyboard is, as the pane it feeds.
    fn keyboard_key(&self, window: WindowId) -> Option<PaneKey> {
        let region = self.windows[window].composition.focused_region()?;
        Some(PaneKey::new(&region.daemon, region.pane.as_ref()?))
    }

    fn channel_of(&self, daemon: &DaemonId) -> Option<Arc<dyn BackendChannel>> {
        self.backends.get(daemon).map(|backend| Arc::clone(&backend.channel))
    }

    /// [`locate`], for a caller already holding the session.
    fn locate(&self, pane: &PaneId) -> Option<(DaemonId, TabId)> {
        let mut found: Option<(DaemonId, TabId)> = None;
        for (id, backend) in &self.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let Some(held) = mirror.pane(pane) else { continue };
            if let Some((first, ..)) = &found {
                log::warn(
                    "pane.ambiguous",
                    fields! {
                        "pane" => pane.to_string(),
                        "daemons" => format!("{first}, {id}"),
                        "impact" => "the first of them was used, so a command about this name may \
                                     reach the wrong machine",
                        "check" => "this should be impossible: names are minted unique across \
                                    daemons. Look for a saved pane-name file read back under a \
                                    different mint, or two Musters writing one",
                    },
                );
                break;
            }
            found = Some((id.clone(), held.tab.clone()));
        }
        found
    }

    /// The tab whose copy on some machine keeps a place for `pane` as another machine's: a pane
    /// no machine that answers holds, which only a tab's tree still names.
    fn keeping_a_place_for(&self, pane: &PaneId) -> Option<TabId> {
        self.mirrors().values().find_map(|mirror| {
            mirror.tabs().find(|tab| tab.copy.keeps_foreign(pane)).map(|tab| tab.id.clone())
        })
    }

    /// Puts a window's keyboard on a pane, bringing the pane's tab on screen when it is not.
    fn point_keyboard_at(
        &mut self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
    ) -> Result<(), Refusal> {
        let region = match self.region_holding(window, daemon, pane) {
            Some(region) => region,
            // Not on screen, which is the interesting half. An agent that finished or is
            // waiting for somebody is most often in a tab no region is showing, so a focus
            // request that refused there would leave the sidebar listing panes nobody can
            // reach - a display, not attention routing.
            None => self.surface(window, daemon, pane)?,
        };
        self.windows[window].composition.focus_pane(region, pane.clone());
        if let Some((_, tab)) = self.locate(pane) {
            self.windows[window].presentation.folded_tabs.remove(&tab);
        }
        Ok(())
    }

    /// Whether a window's keyboard can go to a pane by itself: a daemon here still holds the pane,
    /// it is visible in its tab, and no other window holds the tab, as this process last heard.
    fn reachable(&self, window: WindowId, pane: &PaneKey) -> bool {
        let Some(backend) = self.backends.get(&pane.daemon) else { return false };
        let tab = {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let Some(held) = mirror.pane(&pane.pane) else { return false };
            if mirror.tab(&held.tab).is_some_and(|tab| {
                tab.hidden || tab.float(&pane.pane).is_some_and(|float| float.minimized)
            }) {
                return false;
            }
            held.tab.clone()
        };
        self.holding.elsewhere(&self.windows[window].name, &tab).is_none()
    }

    /// The window to treat as in front once `closing` has closed: the open one that came to the
    /// front most recently, as the record says. The shell says which is key a moment later; this
    /// is what a request naming no window means until it does.
    fn front_after_closing(&self, closing: WindowId) -> WindowId {
        let focused = |window: &Window| {
            self.holding.holders().window(&window.name).map_or(0, |held| held.focused)
        };
        self.windows
            .iter()
            .filter(|(id, window)| *id != closing && window.is_open())
            .max_by_key(|(_, window)| focused(window))
            .map_or(closing, |(id, _)| id)
    }

    /// The open window here holding a tab, if one does.
    ///
    /// Open meaning it has said so and not since closed: a closed window's tab is asked about by
    /// reopening it (`reopened_for`), and a window not yet opened has nothing on screen to act in.
    fn window_holding(&self, tab: &TabId) -> Option<WindowId> {
        let holder = self.holding.holders().holder(tab)?;
        let window = self.windows.named(holder.as_str())?;
        self.holding.has_opened(holder).then_some(window)
    }

    fn next_socket_path(&mut self) -> String {
        // A pid in the name because nothing else can legitimately own this path, which is
        // what makes unlinking a stale one safe.
        let name = format!("muster-{}-{}.sock", std::process::id(), self.next_socket);
        self.next_socket += 1;
        std::env::temp_dir().join(name).to_string_lossy().into_owned()
    }
}

/// The windows a request is about: the one it came from, and the one that answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// The window the request names, else the one holding the tab of the pane it was sent from,
    /// else the one in front.
    pub(crate) from: WindowId,
    /// The window holding the tab or pane the request is about, when an open one here does, and
    /// `from` otherwise.
    pub(crate) to: WindowId,
}

/// Which windows a request is for, in MIP-6's order.
///
/// What a request is about comes first, because a tab is in exactly one window and acting on it
/// from any other is refused: a notification clicked in one window, or a `muster` command run in
/// a pane of one, about a pane in another, is answered by the window holding it. Then the window
/// the request names, then the window holding the pane it was sent from (`$MUSTER_PANE`), then
/// the one in front.
///
/// A window name this process has none by is refused even when the request's pane decides,
/// rather than read as some other window: a caller that named one meant it, and is better told
/// it was wrong than left believing it was right.
pub(crate) fn resolve(request: &Request) -> Result<Resolved, String> {
    let session = poison::lock(&SESSION, "session");
    let named = if request.window.is_empty() {
        None
    } else {
        let named = session.windows.named(&request.window).ok_or_else(|| {
            let here: Vec<String> =
                session.windows.values().map(|window| window.name.to_string()).collect();
            format!(
                "this Muster has no window called {}, so nothing was done. Its windows are: {}. \
                 `muster window list` names every window there is.",
                request.window,
                here.join(", ")
            )
        })?;
        if session.windows[named].is_closed()
            && !request.payload.as_ref().is_some_and(asks_a_closed_window)
        {
            return Err(format!(
                "the window {} is closed, so nothing was done in it. Its tabs are still its own: \
                 `muster window reopen {}` opens it again, and going to one of its tabs does too.",
                request.window, request.window
            ));
        }
        Some(named)
    };
    let tab_of = |pane: &str| {
        let pane = PaneId::new(pane);
        session.locate(&pane).map(|(_, tab)| tab).or_else(|| session.keeping_a_place_for(&pane))
    };
    let from = named
        .or_else(|| {
            let tab = (!request.from_pane.is_empty()).then(|| tab_of(&request.from_pane))??;
            session.window_holding(&tab)
        })
        .unwrap_or(session.front);
    let about =
        request.payload.as_ref().and_then(muster_proto::names).and_then(|names| match names {
            Names::Tab(tab) => Some(TabId::new(tab)),
            Names::Pane(pane) => tab_of(pane),
        });
    let to = about.and_then(|tab| session.window_holding(&tab)).unwrap_or(from);
    Ok(Resolved { from, to })
}

/// Whether a request may name a window somebody has closed: opening it again, closing it once
/// more, asking about it, and the shell saying it lost the keyboard on the way out.
fn asks_a_closed_window(payload: &request::Payload) -> bool {
    matches!(
        payload,
        request::Payload::OpenWindow(_)
            | request::Payload::CloseWindow(_)
            | request::Payload::AskToCloseWindow(_)
            | request::Payload::ReadWindow(_)
            | request::Payload::WindowFocus(_)
    )
}

/// The pane a window's keyboard feeds, if it has one.
pub(crate) fn keyboard_pane(window: WindowId) -> Result<Option<Arc<AttachedPane>>, String> {
    let session = poison::lock(&SESSION, "session");
    if let Some(pane) = session.keyboard_pane(window) {
        return Ok(Some(pane));
    }
    if let Some(key) = session.keyboard_key(window) {
        session.require_terminal(&key.daemon, &key.pane)?;
    }
    Ok(None)
}

pub(crate) fn require_terminal(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    poison::lock(&SESSION, "session").require_terminal(daemon, pane)
}

pub(crate) fn canvas_has_keyboard(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> bool {
    let session = poison::lock(&SESSION, "session");
    let focused =
        session.keyboard_key(window).is_some_and(|key| &key.daemon == daemon && &key.pane == pane);
    focused
        && session.backends.get(daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(pane).is_some_and(|record| record.kind.canvas().is_some())
        })
}

pub(crate) struct ImageDestination {
    pub(crate) key: PaneKey,
    pub(crate) input: Arc<ImageInput>,
    pub(crate) socket: String,
    pub(crate) remote: bool,
    pub(crate) ready: bool,
    pub(crate) connected: bool,
}

pub(crate) fn image_destination(
    window: WindowId,
    named: Option<PaneKey>,
) -> Result<Option<ImageDestination>, String> {
    let session = poison::lock(&SESSION, "session");
    let Some(key) = named.or_else(|| session.keyboard_key(window)) else { return Ok(None) };
    session.require_terminal(&key.daemon, &key.pane)?;
    let Some(backend) = session.backends.get(&key.daemon) else { return Ok(None) };
    let mirror = poison::lock(&backend.mirror, "mirror");
    let Some(pane) = mirror.pane(&key.pane) else { return Ok(None) };
    Ok(Some(ImageDestination {
        ready: pane.image_paste,
        key,
        input: backend.images.clone(),
        socket: backend.socket_path.clone(),
        remote: backend.remote_host.is_some(),
        connected: backend.follower.connection().control().is_some()
            && backend.follower.connection().input_ready(),
    }))
}

pub(crate) fn cancel_image(daemon: &DaemonId, pane: &PaneId) {
    let input = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.images.clone());
    if let Some(input) = input {
        input.forget(pane);
    }
}

fn cancel_all_images(daemon: &DaemonId) {
    let input = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.images.clone());
    if let Some(input) = input {
        input.forget_all();
    }
}

/// A pane this window is drawing, by name: the one under the pointer, or the one a held paste
/// came from.
pub(crate) fn attached_pane(daemon: &DaemonId, pane: &PaneId) -> Option<Arc<AttachedPane>> {
    poison::lock(&SESSION, "session").panes.get(daemon)?.get(pane).map(Arc::clone)
}

/// Whether the config lets a program in a pane set the clipboard.
fn clipboard_writes_allowed() -> bool {
    poison::lock(&SETTINGS, "daemon-settings")
        .as_ref()
        .is_none_or(|settings| settings.clipboard_write.allowed())
}

/// Whether this window's keyboard follows a pane the request makes.
///
/// Only ever consulted for a request that makes one, and it is the one thing about a mutation
/// that is Muster's own answer rather than the daemon's. Two callers want opposite things:
/// pressing a key means "I made this and I am looking at it", and a script means "make it and
/// leave my cursor alone" - an agent opening three panes must not drag somebody's keyboard
/// through all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keyboard {
    Follows,
    StaysPut,
}

/// A submission's refusal and its unanswered detail, as two log fields of which at most one is
/// set - so a search for refusals in a run log does not turn up changes that may have happened.
fn refused_or_unanswered<T>(outcome: &Result<T, Refusal>) -> (String, String) {
    match outcome {
        Ok(_) => (String::new(), String::new()),
        Err(Refusal::Unanswered { detail, .. }) => (String::new(), detail.clone()),
        Err(refusal) => (refusal.to_string(), String::new()),
    }
}

/// Asks the daemon showing this window for a change.
///
/// Nothing is applied here that the daemon did not say: what happened arrives on the daemon's
/// own events, which reach the mirror before the answer does, so by the time this returns the
/// mirror already shows it (`architecture.md`, view = f(daemon state)).
///
/// The one exception is where the keyboard ends up, which is Muster's own state and not the
/// daemon's. A split you asked for takes it, because that is what pressing the key meant.
///
/// The channel is taken out from under the lock before the request goes, because a request
/// is a round trip and holding the session across one would stall every event arriving from
/// every other daemon behind a wedged one.
pub(crate) fn submit(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
    keyboard: Keyboard,
) -> Result<Outcome, Refusal> {
    submit_from(window, daemon, intent, keyboard, None)
}

/// The pane a split onto another machine came from, and the side it asked for.
pub(crate) struct Beside {
    pub(crate) pane: PaneKey,
    pub(crate) side: Side,
}

/// [`submit`], for a pane made on another machine than the pane it was split from.
///
/// The intent alone cannot say which pane that was: it names a pane on the machine it goes to,
/// or none at all when that machine is joining the tab. The new pane takes its text size from
/// the pane that was split, and a machine joining the tab goes on the side asked for.
#[allow(clippy::too_many_lines)]
pub(crate) fn submit_from(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
    keyboard: Keyboard,
    split: Option<&Beside>,
) -> Result<Outcome, Refusal> {
    let (region, source, channel) = {
        let mut session = poison::lock(&SESSION, "session");
        // Which pane this request came from, for a pane it may be about to make. A split names
        // the pane it splits; ⌘T names nothing, so the answer is the pane in front of whoever
        // asked. Read here rather than after the round trip, because by then the keyboard may
        // have moved.
        let source = match intent {
            _ if split.is_some() => split.map(|split| split.pane.clone()),
            BackendIntent::CreatePane { placement: PanePlacement::Beside { pane, .. }, .. } => {
                Some(PaneKey::new(daemon, pane))
            }
            BackendIntent::CreatePane {
                placement: PanePlacement::Floating { anchor: Some(pane), .. },
                ..
            } => Some(PaneKey::new(daemon, pane)),
            BackendIntent::CreatePane {
                placement:
                    PanePlacement::NewTab { .. }
                    | PanePlacement::JoinTab { .. }
                    | PanePlacement::Floating { anchor: None, .. },
                ..
            } => session.keyboard_key(window),
            _ => None,
        };
        // Which region this is about, for the keyboard afterwards. None is an answer rather
        // than a failure for an intent that names nothing on screen.
        let region = match intent {
            // A rename is about a thing rather than about what is on screen, and requiring a
            // region would refuse the case the feature exists for: the sidebar lists every
            // pane every daemon holds, and the ones worth naming are the ones no region is
            // showing. Arranging the list is the same: the rows worth dragging are very often
            // the ones no region is showing. A new tab has no region until it exists.
            BackendIntent::CreatePane {
                placement:
                    PanePlacement::NewTab { .. }
                    | PanePlacement::JoinTab { .. }
                    | PanePlacement::Floating { .. }
                    | PanePlacement::InTree { .. },
                ..
            }
            | BackendIntent::WriteCanvas { .. }
            | BackendIntent::RenamePane { .. }
            | BackendIntent::SetPaneColor { .. }
            | BackendIntent::CompactPane { .. }
            | BackendIntent::ClearPane { .. }
            | BackendIntent::MarkUnread { .. }
            | BackendIntent::SetPanePluginSettings { .. }
            | BackendIntent::RestartAgent { .. }
            | BackendIntent::RenameTab { .. }
            | BackendIntent::SetTabColor { .. }
            | BackendIntent::SetTabTree { .. }
            | BackendIntent::SetFloating { .. }
            | BackendIntent::SetTabHidden { .. }
            | BackendIntent::MakerClosed { .. }
            | BackendIntent::SwapPanes { .. }
            | BackendIntent::QuietPane { .. }
            | BackendIntent::ReopenPane { .. }
            | BackendIntent::MovePane { .. } => None,
            // A hidden pane is in no window, so no region could ever be asked for, and it is
            // reached only by its name - from the hidden list or a script that made it - never
            // by being whatever the keyboard happened to be on.
            BackendIntent::ClosePane { pane, .. } if session.hidden(daemon, pane) => None,
            // Where a new pane goes is a fact about the tab's tree, on the same terms as
            // moving one, so this asks the window rather than requiring it: the keyboard
            // follows the new pane when a region is showing the tab it landed in, and stays
            // where it is when none is. Requiring a region refused the case the feature is
            // most needed for - an agent told to make panes, whose own pane is in a tab
            // somebody moved off screen - and the way through was taking the keyboard off
            // whatever a person was doing in the tab that is on screen.
            //
            // Closing deliberately stays below. Its argument is the same on paper and its
            // risk is not: it destroys something, and `muster docs limits` already singles
            // it out as the one command whose default destroys the pane it runs in.
            BackendIntent::CreatePane { placement: PanePlacement::Beside { pane, .. }, .. } => {
                session.region_holding(window, daemon, pane)
            }
            BackendIntent::ClosePane { pane, .. }
            | BackendIntent::ResizePane { pane, .. }
            | BackendIntent::ZoomPane { pane } => Some(
                session
                    .region_holding(window, daemon, pane)
                    .ok_or_else(|| Refusal::Declined(not_showing(daemon)))?,
            ),
            // Both keep the region requirement, which now means the window holds this tab
            // rather than that it is the tab on screen. A window shows one tab at a time, so
            // the old reading would refuse closing any tab but the one you are looking at -
            // and `muster tab close --tab <t>` naming another is the ordinary case. What it
            // still refuses is a tab in a session this window is not attached to, which is
            // what the guard was protecting against.
            BackendIntent::CloseTab { tab } | BackendIntent::SetSplitRatio { tab, .. } => session
                .region_for_tab(
                window,
                daemon,
                tab,
                matches!(intent, BackendIntent::CloseTab { .. }),
            )?,
        };
        let channel = session.channel_of(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "the daemon {daemon} is in this window's composition and is not being \
                     followed, which is a bug in the core rather than a state to recover from"
            ))
        })?;
        // Taken before asking. The daemon describes a new tab to every window before this one
        // hears the answer, and a tab nobody held in that moment would go to whichever window
        // came to the front last (kan a_2Mhi0EZlv). One the request then fails to make is a
        // row for a name nothing will ever use, which the next window to open prunes.
        if let Some(tab) = made_tab(intent) {
            let me = session.windows[window].name.clone();
            session.holding.making(&me, tab);
        }
        (region, source, channel)
    };

    if let Some(outcome) = rearranged_as_tree(window, daemon, intent) {
        publish("intent");
        return outcome;
    }
    let outcome = submit_on(channel.as_ref(), intent);
    let Ok(Outcome { created, created_tab, .. }) = &outcome else {
        return outcome;
    };

    let mut session = poison::lock(&SESSION, "session");
    // A tab this request made is this window's, and comes on screen only when the keyboard goes
    // with it - the tab on screen is where the keyboard is, so showing it is moving the keyboard.
    // cmd+T asks for that; a script does not, and an agent making three tabs must not drag
    // somebody through all three (kan a_2WEHtnf1Y). A move never asks: it makes a place to put a
    // pane, and bringing that on screen would answer "pull that pane out of the split" by moving
    // them somewhere they did not ask to go. A window showing nothing shows the tab whatever was
    // asked, because a window with a tab and nothing on screen is a blank one. The tab is listed
    // and named either way, and `muster tab focus` goes to it.
    if created_tab.is_some()
        && let Some(tab) = made_tab(intent)
    {
        let composition = &mut session.windows[window].composition;
        composition.hold(tab.clone());
        let shown =
            keyboard == Keyboard::Follows && !matches!(intent, BackendIntent::MovePane { .. });
        if shown || composition.showing().is_none() {
            composition.surface(daemon, tab);
        }
    }
    if let Some(created) = created {
        let made = PaneKey::new(daemon, created);
        // A pane opens at the size of the pane it came from, which is what Ghostty does
        // (`window-inherit-font-size`, on by default) and what somebody who has finally made a
        // pane readable means by splitting it. Whatever the keyboard does: an agent's `muster
        // pane new` leaves the cursor alone and still makes a pane beside one that was sized.
        //
        // A pane another client made inherits nothing. There is no request to have come from,
        // and taking whatever this window happened to be focused on would be an answer nobody
        // asked for.
        if let Some(source) = &source {
            session.font_sizes.inherit(&made, source);
        }
        // A pane joining a tab has no region until a reconcile sees the daemon's part of the
        // tab. The mirror already holds it, since a daemon's events arrive before its answer,
        // but the reconcile behind them runs on the daemon's notice thread and may not have
        // yet - and without the region the keyboard could not follow the new pane.
        if matches!(
            intent,
            BackendIntent::CreatePane {
                placement: PanePlacement::JoinTab { .. } | PanePlacement::InTree { .. },
                ..
            }
        ) {
            session.reconcile(daemon);
        }
        let composition = &mut session.windows[window].composition;
        let region = region.or_else(|| match intent {
            BackendIntent::CreatePane { placement: PanePlacement::JoinTab { tab, .. }, .. } => {
                let joined = composition.region_of(daemon, tab)?;
                // Beside the region holding the split pane rather than at the tab's end, where
                // opening a region puts it. A tab lays its machines side by side, so up and down
                // read as before and after: left or up puts the machine first.
                if let Some(split) = split
                    && let Some(beside) = composition.region_of(&split.pane.daemon, tab)
                {
                    let before = matches!(split.side, Side::Left | Side::Up);
                    composition.place_region(joined, beside, before);
                }
                Some(joined)
            }
            BackendIntent::CreatePane { placement: PanePlacement::InTree { at, .. }, .. } => {
                composition.region_of(daemon, &at.tab)
            }
            BackendIntent::CreatePane {
                placement: PanePlacement::Floating { tab, .. }, ..
            } => composition.region_of(daemon, tab),
            _ => None,
        });
        if let (Some(region), Keyboard::Follows) = (region, keyboard) {
            composition.focus_pane(region, created.clone());
            if let Some((_, tab)) = session.locate(created) {
                session.windows[window].presentation.folded_tabs.remove(&tab);
            }
        }
    }
    drop(session);
    // Always, so a caller that asks for the view next sees what it asked for. The mirror is
    // already current, but the daemon's notices are announced on a thread of their own, and
    // the publish behind them may not have run yet. One that finds nothing new sends nothing.
    publish("intent");
    // The pane, so a caller can name it in its next breath: the name was minted inside this
    // call. The refusal's kind survives rather than being flattened to its sentence. A daemon
    // saying it does not hold what was named is the one a caller may have to reword: asked
    // about a pane no machine holds, its answer is correct on its own terms and misleading
    // where it lands (`handler::placed`).
    outcome
}

/// The tab a request makes under a name the window chose, when it makes one.
///
/// A move into a Muster tab on another machine makes a part of that tab here, under a name the
/// window already holds, so it is not one - and neither is a pane joining such a tab.
///
/// Nor is a hidden tab, which no window takes.
fn made_tab(intent: &BackendIntent) -> Option<&TabId> {
    match intent {
        BackendIntent::CreatePane {
            placement: PanePlacement::NewTab { tab, hidden: false },
            ..
        }
        | BackendIntent::ReopenPane { tab, .. }
        | BackendIntent::MovePane {
            to: MoveDestination::NewTab { tab, hidden: false, .. }, ..
        } => Some(tab),
        _ => None,
    }
}

/// Takes the shell's word that nothing is painting a pane, and starts another bridge if the
/// pane is still there to paint.
///
/// The shell knows one thing the core cannot see - its own subprocess ended - and the core
/// knows the one place to look it up. A pane the daemon has dropped disappears from the window
/// here. A pane it still holds gets a replacement, which is what a laptop swapping ethernet for
/// wifi needs: the ssh under every devenv pane dies with the route, and until this the panes
/// stayed on screen showing a dead terminal until somebody relaunched Muster.
///
/// `process_alive` is what separates the two things a surface ending can mean. False is the
/// bridge exiting on its own, which is the case worth replacing. True is Muster tearing the
/// surface down - the pane left the window, or its surface is being rebuilt - and starting
/// another bridge for that would be racing the one that is about to start.
///
/// It does *not* separate "the connection blinked" from "the pane is gone", which is what the
/// card that asked for this expected of it: a bridge whose pane closed exits on its own too.
/// The mirror answers that, and the interval between exits answers the harder question of
/// whether replacing it is going to help (`muster_core::respawn`).
pub(crate) fn bridge_exited(daemon: &str, pane: &str, process_alive: bool) {
    let daemon = DaemonId::new(if daemon.is_empty() { LOCAL } else { daemon });
    log::info(
        "bridge.exited.reported",
        fields! {
            "daemon" => daemon.to_string(),
            "pane" => pane.to_string(),
            "process_alive" => process_alive.to_string(),
        },
    );
    let key = PaneKey::new(&daemon, &PaneId::new(pane));
    if process_alive {
        // The wait starts again. A pane keeps its link while its surface is thrown away and
        // built again, so the replacement bridge has to attach too - and a replacement that
        // never arrives is the same dark pane, which is the case `bridge_link` names as the
        // reason its accept loop runs more than once. Not an ask: this notice can arrive after
        // the new surface's start was reported, and must not take that start back.
        if require_terminal(&daemon, &key.pane).is_ok() {
            watchdog::restarted(key);
        }
        return;
    }
    // Nothing to add about how it ended: this arrival says only that a surface's command is
    // gone, which is `Ended::unsaid` by definition.
    bridge_ended(&key, &Ended::unsaid());
}

/// Takes the shell's word that it acted on the number a view carried for this pane's bridge.
///
/// What the watch on panes nothing has dialed times its asking from, because the shell can reach
/// a view minutes after the core published it: timed from the ask, the watch replaced bridges
/// that were only slow to spawn, and asked nine times in two minutes for a pane the shell had not
/// reached once (kan a_2YBZU4Ujx). A report for an older number than the latest ask is about a
/// surface the shell is about to replace, so it starts nothing on the clock.
pub(crate) fn bridge_started(daemon: &str, pane: &str, restarts: u32) {
    let daemon = DaemonId::new(if daemon.is_empty() { LOCAL } else { daemon });
    let key = PaneKey::new(&daemon, &PaneId::new(pane));
    // Against the count the window drawing it was shown, which is that window's. A pane is in one
    // window, and only that one keeps a baseline for it.
    let latest = {
        let session = poison::lock(&SESSION, "session");
        // The holder of the pane's tab rather than the first window with a baseline: between a
        // tab moving and the next publish, the window it left still has one.
        let holder = session
            .locate(&key.pane)
            .and_then(|(_, tab)| session.window_holding(&tab))
            .filter(|window| session.windows[*window].bridge_baselines.contains_key(&key));
        match holder {
            Some(window) => session.bridge_restarts(window, &key),
            None => session.respawns.restarts(&key),
        }
    };
    let current = restarts >= latest;
    log::info(
        "bridge.started",
        fields! {
            "daemon" => daemon.to_string(),
            "pane" => pane.to_string(),
            "bridge_restarts" => restarts.to_string(),
            "latest" => latest.to_string(),
        },
    );
    if current {
        watchdog::started(&key);
    }
}

/// Panes whose bridge is known to be gone, and whose replacement has not dialed yet.
///
/// Two things watch a bridge die, and either may arrive first: the link socket this window
/// bound for the pane, which is the one that reliably does, and the renderer reporting that a
/// surface's command exited. The second arrival is not a second death.
///
/// A leaf lock: nothing is called while it is held, so it can be taken from a call site that
/// already holds `SESSION` and from one that holds nothing without an ordering to remember.
static DARK: Mutex<BTreeSet<PaneKey>> = Mutex::new(BTreeSet::new());

/// A pane's bridge has stopped, said in its own words on the socket the app bound for it.
///
/// The arrival that actually happens. `bridge_exited` above is the renderer's, which two field
/// runs on 0.4.1 show never coming (kan a_2IRcMjFs0); this one needs no cooperation from
/// libghostty or from the dying process, because what ended is a connection this window owns.
pub(crate) fn bridge_ended(pane: &PaneKey, ended: &Ended) {
    if require_terminal(&pane.daemon, &pane.pane).is_err() {
        return;
    }
    // One death, however many things noticed it. Both watches can fire for one bridge, and
    // counting the second would spend a pane's replacements twice as fast as it earned them.
    //
    // Scoped rather than left to the temporary's lifetime, because everything below this takes
    // `SESSION` and a guard living to the end of the `if` statement would make this the one
    // place that holds `DARK` across a call - which is the whole of what the leaf-lock rule on
    // it is for.
    let news = { poison::lock(&DARK, "dark-panes").insert(pane.clone()) };
    if !news {
        return;
    }
    log::info(
        "bridge.ended",
        fields! {
            "pane" => pane.to_string(),
            "ending" => ended.ending.as_str(),
            "reason" => ended.reason.clone().unwrap_or_else(|| "(it said nothing)".into()),
            "rendered" => ended.rendered.to_string(),
        },
    );
    // The wait starts again, carrying what this bridge said: a pane that stays dark after a
    // refused attach can then say why rather than pointing at a log file.
    watchdog::ended(pane.clone(), ended.clone());
    // The mirror may not have heard yet that a pane whose bridge was let go has closed: the
    // bridge hears on its stream and the window on its control connection, in no order. A
    // bridge whose pane closed says `gone`, which is never replaced, so nothing here waits.
    replace_bridge(pane, ended.ending);
}

/// Starts another bridge for a pane whose last one ended, or says why it will not.
///
/// Nothing is spawned here. The shell owns the surfaces and a bridge is a surface's command,
/// so what this does is count the replacement and publish - and the view carrying a number the
/// shell has not seen for this pane is what makes it build one.
fn replace_bridge(pane: &PaneKey, ending: Ending) {
    let (decision, why) = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            drop(session);
            log::info(
                "bridge.replacing.skipped",
                fields! { "pane" => pane.to_string(), "why" => "the window is quitting" },
            );
            return;
        }
        let gone = if !session.holds(pane) {
            Some("the daemon no longer holds this pane")
        } else if !session.in_a_held_tab(pane) {
            // Its tab went to another window, and letting go of the pane is what this bridge
            // ending was. Another would take the pane back from the window that has the tab
            // now.
            Some("its tab is in another window now")
        } else {
            None
        };
        match gone {
            None => (Some(session.respawns.ended(pane, clock::monotonic_now(), ending)), ""),
            Some(why) => {
                // The pane closed or left, which are the other reasons a bridge exits on its
                // own. What is left is the record of what was tried, which belongs to a pane
                // this window no longer draws.
                session.respawns.forget(pane);
                // And the wait `bridge_ended` has just started for it, with its dark-pane entry.
                // `prune` takes both back for a pane the mirror drops, but when the mirror
                // dropped this one before its bridge's ending arrived, that prune has already
                // run and will not run for this pane again - so nothing else would ever remove
                // them. Both locks are leaves, so taking them under `SESSION` is allowed.
                watchdog::closed(pane);
                poison::lock(&DARK, "dark-panes").remove(pane);
                (None, why)
            }
        }
    };

    let Some(decision) = decision else {
        log::info("bridge.replacing.skipped", fields! { "pane" => pane.to_string(), "why" => why });
        return;
    };
    match decision {
        Decision::Start(count) => {
            log::info(
                "bridge.replacing",
                fields! { "pane" => pane.to_string(), "attempt" => count.to_string() },
            );
            watchdog::ask(pane, Ask::Replacement);
            publish("bridge_replaced");
        }
        // Written down and not raised in the roster, although this is a pane nobody can type
        // into. The typeable watch already reports exactly that, and reports it here: the wait
        // restarted when the bridge exited, so five seconds after this a pane with nothing
        // dialing its socket says so on its own row. A second problem beside it would be two
        // rows about one pane, and this is the half that belongs in the log - what was tried,
        // and the one remedy nobody guesses.
        Decision::GiveUp(tried) => log::warn(
            "bridge.replacing.stopped",
            fields! {
                "pane" => pane.to_string(),
                "tried" => tried.to_string(),
                "detail" => respawn::gave_up(pane, tried),
            },
        ),
        // Not a warning. Everything worked: somebody asked for this pane in another window and
        // got it, which is the arrangement the daemon allows and the one Muster asked for on
        // their behalf. What would be wrong is taking it back, and this is that not happening.
        Decision::Yield => log::info(
            "bridge.yielded",
            fields! { "pane" => pane.to_string(), "detail" => respawn::yielded(pane) },
        ),
        // Nothing to attach to. A replacement here would be a bridge aimed at a pane the
        // daemon has just said does not exist, and its failure to dial would read as a machine
        // nobody can reach (kan a_2LMpvavhA).
        Decision::Leave => log::info(
            "bridge.replacing.skipped",
            fields! {
                "pane" => pane.to_string(),
                "why" => "the daemon says this pane's terminal no longer exists",
            },
        ),
    }
}

/// Gives a pane a bridge because somebody asked for one, and says whether there was a pane.
///
/// A person asking is not a retry, so the run of failures starts over rather than continuing.
/// Whoever ran this has usually just done something about the cause - brought the machine
/// back, or the network to it - and it is also the only way back for a pane the limit has
/// stopped rebuilding, which is what makes stopping affordable at all.
///
/// `false` is a pane no mirror in this window holds. Not an error here: the caller phrases it,
/// because the same answer reaches a person typing a name and a menu item that read one off
/// the view it was drawn from.
pub(crate) fn reattach(pane: &PaneKey) -> bool {
    let restarts = {
        let mut session = poison::lock(&SESSION, "session");
        if !session.holds(pane) {
            return false;
        }
        session.respawns.asked(pane, clock::monotonic_now())
    };
    log::info(
        "bridge.reattach.asked",
        fields! { "pane" => pane.to_string(), "restarts" => restarts.to_string() },
    );
    // Made whatever the shell has not started yet: this is the way back for a pane whose shell
    // got an ask and never started a bridge, which nothing automatic asks about again.
    watchdog::ask(pane, Ask::Person);
    publish("reattach");
    true
}

/// Asks for a bridge for a pane nothing has dialed, because nothing else is going to.
///
/// The other door into [`replace_bridge`]'s one mechanism, and the reason it exists: that one
/// runs when a bridge *ends*, and a replacement that was decided on and never started has no
/// exit to run it. Everything downstream is identical - count it and publish, and the view
/// carrying a number the shell has not seen is what makes it build the surface a bridge is the
/// command of.
///
/// Called from the watch that already knows which panes nothing is dialing, so this is told
/// when rather than deciding it. Whether asking is right at all is `respawn`'s.
pub(crate) fn bridge_stalled(pane: &PaneKey, deadline: u64) {
    let asked = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            return;
        }
        if !session.holds(pane) {
            session.respawns.forget(pane);
            return;
        }
        session.respawns.stalled(pane, clock::monotonic_now())
    };

    // `None` is a pane whose bridges are ending on their own, so the replacement policy has
    // already answered for it - it started another, or it stopped, or it left the pane to the
    // window that took it. Asking here would restart a ladder that has just stopped.
    let Some(restarts) = asked else { return };
    log::info(
        "bridge.stalled",
        fields! {
            "pane" => pane.to_string(),
            "restarts" => restarts.to_string(),
            "quiet_for_ms" => (deadline / 1_000_000).to_string(),
        },
    );
    publish("bridge_stalled");
}

fn conversation_group(
    group: Option<GroupKey>,
    target: &muster_core::attention::ConversationTarget,
) -> GroupKey {
    group.unwrap_or_else(|| GroupKey { daemon: DaemonId::new(""), group: target.group.clone() })
}

/// Whether a mirror in this window holds the pane. [`Session::holds`], for a caller already
/// borrowing another part of the session.
fn mirrored(backends: &BTreeMap<DaemonId, Backend>, pane: &PaneKey) -> bool {
    backends
        .get(&pane.daemon)
        .is_some_and(|backend| poison::lock(&backend.mirror, "mirror").pane(&pane.pane).is_some())
}

/// Why an intent about something on screen could not be sent.
fn not_showing(daemon: &DaemonId) -> String {
    format!(
        "the daemon {daemon} is not showing that pane or tab in this window, so nothing was \
         asked of anything. Either it closed while this was in flight, or the request names \
         something in a session this window is not attached to."
    )
}

/// Points a window's keyboard at a pane: this window's, or the window here holding the pane's tab.
///
/// No daemon is told. Which pane has the keyboard is Muster's own cursor, and a daemon serving
/// several windows has no single answer to hold (MIP-3, section 14).
///
/// A pane in a tab another open window here holds is gone to in that window, which comes
/// forward: ⌘⇧A and a pane's banner pick a pane wherever it is, and showing it here would take
/// its terminals from the window showing them.
pub(crate) fn focus(asked: WindowId, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
    // Going to a hidden pane brings it back first, into the window that asked: a banner about
    // it, the chord to whatever asks, and a click on its row all mean "show me this".
    if is_hidden(daemon, pane) {
        bring_back_tab_of(asked, daemon, pane)?;
    }
    let (tab, window) = {
        let session = poison::lock(&SESSION, "session");
        let tab = session.locate(pane).map(|(_, tab)| tab);
        let holder = tab.as_ref().and_then(|tab| session.window_holding(tab));
        (tab, holder.unwrap_or(asked))
    };
    let key = PaneKey::new(daemon, pane);
    let (minimized, raise_float) = {
        let session = poison::lock(&SESSION, "session");
        let view = session.view(window);
        let active = view.floating.iter().position(|float| float.key == key);
        if let Some(active) = active {
            let float = &view.floating[active];
            (float.minimized, view.floating[active + 1..].iter().any(|above| !above.minimized))
        } else {
            let parked = session.backends.get(daemon).and_then(|backend| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let tab = mirror.tab(tab.as_ref()?)?;
                tab.float(pane).map(|float| {
                    (
                        float.minimized,
                        tab.copy.floating.last().is_some_and(|last| last.pane != *pane),
                    )
                })
            });
            parked.unwrap_or_default()
        }
    };
    if minimized {
        set_floating(window, &key, tab.as_ref(), muster_core::floating::Change::Minimized(false))?;
    }
    if raise_float {
        use muster_core::floating::{Change, StackPosition};
        set_floating(window, &key, tab.as_ref(), Change::StackPosition(StackPosition::Front))?;
    }
    if let Some(tab) = tab
        && reopened_for(window, &tab, pane.as_str())
    {
        return Ok(());
    }
    poison::lock(&SESSION, "session").point_keyboard_at(window, daemon, pane)?;
    publish("focus");
    if window != asked {
        raise(window);
    }
    Ok(())
}

/// Whether a non-keyboard pane may be zoomed before moving the keyboard to it.
pub(crate) enum ZoomCheck {
    /// Allowed. `already_zoomed` is true when the tab already records this pane as zoomed, so
    /// moving the keyboard to it already fills the tab with it and toggling would unzoom instead.
    Ready { already_zoomed: bool },
    /// Refused before moving focus, so nothing about the window changes.
    Refused(String),
}

pub(crate) fn check_zoom(daemon: &DaemonId, pane: &PaneId) -> ZoomCheck {
    let session = poison::lock(&SESSION, "session");
    let Some(backend) = session.backends.get(daemon) else {
        return ZoomCheck::Ready { already_zoomed: false };
    };
    let mirror = poison::lock(&backend.mirror, "mirror");
    let Some(held) = mirror.pane(pane) else {
        return ZoomCheck::Ready { already_zoomed: false };
    };
    let Some(tab) = mirror.tab(&held.tab) else {
        return ZoomCheck::Ready { already_zoomed: false };
    };
    if tab.float(pane).is_some() {
        return ZoomCheck::Refused("split zoom applies to tiled panes".to_string());
    }
    if !tab.hidden && session.window_holding(&held.tab).is_none() {
        return ZoomCheck::Refused("that pane's tab is not open in any window".to_string());
    }
    let already_zoomed =
        tab.zoomed.as_ref() == Some(pane) || tab.copy_zoomed.as_ref() == Some(pane);
    ZoomCheck::Ready { already_zoomed }
}

/// Puts the keyboard back on the pane it was on before, or forward again after going back.
///
/// `None` is nowhere to go, which is no failure: the first pane a window showed has nothing
/// before it. A pane that has gone since is passed over, and so is one hidden since and one whose
/// tab another window holds now, open or closed: back is somewhere this window can go, not a
/// reason to bring back a pane somebody hid, take a tab from another window or ask for a closed
/// one back.
///
/// The step and the keyboard's move are one, under one hold of the session. Let go between them,
/// a publish could record the pane the keyboard was still on as somewhere it went, and a refusal
/// would leave the history on a pane the keyboard never reached - so the next publish would cut
/// the history there, and every press after would try the same pane again. A refusal, from a
/// record changed under this window, leaves the history as it was and without that pane.
pub(crate) fn walk_focus(window: WindowId, forward: bool) -> Result<Option<PaneKey>, Refusal> {
    let went = {
        let mut guard = poison::lock(&SESSION, "session");
        let session = &mut *guard;
        let mut history = std::mem::take(&mut session.windows[window].focus_history);
        let before = history.clone();
        let reachable = |pane: &PaneKey| session.reachable(window, pane);
        let went = if forward { history.forward(reachable) } else { history.back(reachable) };
        let pointed = match &went {
            Some(pane) => session.point_keyboard_at(window, &pane.daemon, &pane.pane),
            None => Ok(()),
        };
        if let (Err(_), Some(pane)) = (&pointed, &went) {
            history = before;
            history.forget(pane);
        }
        session.windows[window].focus_history = history;
        pointed.map(|()| went)
    }?;
    if went.is_some() {
        publish("focus");
    }
    Ok(went)
}

/// Puts a divider where a drag or a caller left it, named by the turns down the tab's tree as
/// this window draws it, and found from there on whichever machines it divides.
///
/// A tab written as one tree takes the ratio on every part (`rearrange`). A tab spanning machines
/// that no window has written is drawn as its parts side by side: the line between two parts is
/// this window's own region weights, and a line inside a part is that machine's own divider
/// (MIP-8, section 9). Any other tab is one machine's, and `daemon` is it.
pub(crate) fn set_split_ratio(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    path: Vec<Branch>,
    ratio: f32,
) -> Result<Outcome, Refusal> {
    if let Some(done) =
        rearrange(window, tab, &spanning::Change::Ratio { path: path.clone(), ratio })
    {
        return done;
    }
    let side_by_side = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        session.windows[window]
            .composition
            .tab(tab)
            .filter(|held| spanning::spans(held, mirror))
            .map(|held| {
                let (parts, _) = spanning::parts_of(held, mirror, |_| false, |_| false, |_| false);
                spanning::side_by_side_divider(&parts, &path)
            })
    };
    let one_machine = |daemon: &DaemonId, path: Vec<Branch>| {
        submit(
            window,
            daemon,
            &BackendIntent::SetSplitRatio { tab: tab.clone(), path, ratio },
            Keyboard::Follows,
        )
    };
    match side_by_side {
        None => one_machine(daemon, path),
        Some(Some(spanning::Divider::Within { daemon, path })) => one_machine(&daemon, path),
        Some(Some(spanning::Divider::Column { left })) => {
            {
                let mut session = poison::lock(&SESSION, "session");
                let composition = &mut session.windows[window].composition;
                if let Some(region) = composition.region_of(&left, tab) {
                    composition.set_column(region, ratio);
                }
            }
            publish("split_ratio");
            Ok(Outcome::default())
        }
        Some(None) => Err(Refusal::Declined(format!(
            "the tab {tab} has no divider at {path:?} as this window draws it, so nothing moved. \
             A drag that raced a pane closing looks like this; `tabs[].layout` in `muster window \
             --json` says where the dividers are now"
        ))),
    }
}

/// Moves the keyboard one pane along, in the window's own reading order.
///
/// The order crosses machines, so a step can land on another daemon - which is the point of
/// showing two of them - and the pane comes back with its daemon rather than that being assumed
/// to be the one the keyboard just left.
pub(crate) fn step(window: WindowId, direction: Step) -> Result<(), String> {
    let stepped = poison::lock(&SESSION, "session").view(window).step(direction);
    let PaneKey { daemon, pane } = stepped.ok_or_else(|| {
        "this window is showing no panes to step through, so the keyboard stayed where it \
         was. A window with no daemon behind it looks like this, and so does one whose tabs \
         all closed."
            .to_string()
    })?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Evens out the panes around one, in as many requests as it takes.
///
/// Several requests for what is one act to whoever asked, which is the shape this seam usually
/// avoids - and it is unavoidable here, because a backend moves one divider per request and
/// evening a tab out is a statement about all of them at once. Contained by doing the arithmetic
/// in one pure place ([`muster_core::equalize`]) and sending the answer, rather than by growing a
/// backend verb no backend has.
///
/// The region weights go first and are Muster's own, so the tab's parts are already divided by
/// what they hold before the first daemon is asked anything. They are only touched at all when
/// the tab has more than one part: a tab on one machine has a weight that decides nothing, and
/// rewriting it would print a number nobody asked about.
pub(crate) fn equalize(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    evenly: Evenly,
) -> Result<(), Refusal> {
    // A tab written as one tree is evened out across every machine in it, in one write to each
    // part, rather than one machine's part at a time: its parts refuse a divider asked of them.
    let held_in = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).and_then(|backend| {
            poison::lock(&backend.mirror, "mirror").pane(pane).map(|held| held.tab.clone())
        })
    };
    if let Some(tab) = held_in
        && let Some(evened) =
            rearrange(window, &tab, &spanning::Change::Even { pane: pane.clone(), evenly })
    {
        return evened.map(drop);
    }
    let (tab, dividers) = {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "this window is not following the daemon {daemon}, so it holds no arrangement to \
                 even out and nothing moved. This is a bug in the core rather than a state to \
                 recover from - a pane was resolved to a machine the session does not have."
            ))
        })?;
        let held = poison::lock(&backend.mirror, "mirror");
        let tab = held
            .pane(pane)
            .ok_or_else(|| {
                Refusal::Declined(format!(
                    "the daemon {daemon} no longer holds the pane {pane}, so there is no tab to \
                     even out and nothing moved. A pane that closed while the request was in \
                     flight looks like this; `muster window` says what is still there."
                ))
            })?
            .tab
            .clone();
        let layout = held.tree(&tab).ok_or_else(|| {
            Refusal::Declined(format!(
                "the daemon {daemon} no longer holds the tab {tab}, so there is no tree to even \
                 out and nothing moved. A tab that closed while the request was in flight looks \
                 like this; `muster window` says what is still there."
            ))
        })?;
        let dividers = equalize::dividers(layout, pane, evenly).ok_or_else(|| {
            Refusal::Declined(format!(
                "the pane {pane} sits in no {} that could be evened out, so nothing moved. A pane \
                 with nothing beside it is in no row and a pane with nothing above or below it is \
                 in no column; `tabs[].layout` in `muster window --json` says which.",
                evenly.as_str()
            ))
        })?;
        (tab, dividers)
    };

    if evenly == Evenly::Tab {
        let weights = {
            let session = poison::lock(&SESSION, "session");
            let parts: Vec<(RegionId, &DaemonId)> = session.windows[window]
                .composition
                .tab(&tab)
                .into_iter()
                .flat_map(MusterTab::regions)
                .map(|region| (region.id, &region.daemon))
                .collect();
            if parts.len() < 2 {
                Vec::new()
            } else {
                parts
                    .into_iter()
                    .filter_map(|(id, daemon)| {
                        let backend = session.backends.get(daemon)?;
                        let held = poison::lock(&backend.mirror, "mirror");
                        let panes = held.panes_in_tab(&tab).count();
                        // A part the daemon holds no panes in keeps whatever width it had:
                        // a weight of zero is a part nobody can see or grab their way out of,
                        // and the composition refuses one anyway.
                        (panes > 0).then_some((id, panes))
                    })
                    .collect()
            }
        };
        if !weights.is_empty() {
            let mut session = poison::lock(&SESSION, "session");
            for (region, panes) in weights {
                session.windows[window].composition.set_weight(region, weight_of(panes));
            }
            drop(session);
            publish("equalize");
        }
    }

    // Stops at the first refusal rather than pressing on. What is left behind is a tab part way
    // to even, which is ugly and honest; carrying on would send the rest against a tree the
    // daemon has just said it disagrees about, and land dividers somewhere nobody asked for.
    let asked = dividers.len();
    for (sent, divider) in dividers.into_iter().enumerate() {
        submit(
            window,
            daemon,
            &BackendIntent::SetSplitRatio {
                tab: tab.clone(),
                path: divider.path,
                ratio: divider.ratio,
            },
            Keyboard::StaysPut,
        )
        .map_err(|refusal| stopped_evening(daemon, &tab, sent + 1, asked, &refusal))?;
    }
    Ok(())
}

/// Why evening out a tab stopped at one divider, which is the `nth` of `asked`.
fn stopped_evening(
    daemon: &DaemonId,
    tab: &TabId,
    nth: usize,
    asked: usize,
    refusal: &Refusal,
) -> Refusal {
    match refusal {
        Refusal::Unanswered { detail, .. } => Refusal::Unanswered {
            detail: format!(
                "the daemon {daemon} did not answer about divider {nth} of {asked} while evening \
                 out the tab {tab} ({detail}), so that divider may or may not have moved and the \
                 rest were not sent. `muster window --json` says where every pane ended up; \
                 asking again from what it now holds is safe, because a divider is sent as a \
                 position."
            ),
            made: None,
        },
        refusal => Refusal::Declined(format!(
            "the daemon {daemon} refused divider {nth} of {asked} while evening out the tab \
             {tab} ({refusal}), so the tab is part way there and the rest were not sent. \
             `muster window --json` says where every pane ended up; asking again from what it \
             now holds is safe."
        )),
    }
}

/// A part's share of the window, from how many panes it holds.
///
/// The cast is exact for anything a machine could hold: f32 counts whole numbers exactly to
/// sixteen million, and a window with that many panes has other problems.
#[allow(clippy::cast_precision_loss)]
fn weight_of(panes: usize) -> f32 {
    panes as f32
}

/// Moves the keyboard one tab along, in the order the roster lists them.
///
/// The other axis to [`step`]. That one walks the panes the window is *showing*; this walks
/// every tab every attached daemon holds, so it reaches the ones behind the regions - which
/// no chord could otherwise get to, and which the sidebar was the only door to.
///
/// Crosses daemons for the same reason stepping panes does, and one more: a window's tabs are
/// one list to the person reading them, and a walk that stopped at a machine boundary would
/// leave the other machine's tabs unreachable whenever no region was on it.
pub(crate) fn step_tab(window: WindowId, direction: TabStep) -> Result<(), String> {
    let stepped = {
        let session = poison::lock(&SESSION, "session");
        let from = session.windows[window].composition.showing().cloned();
        session.roster(window, &session.view(window)).step(from.as_ref(), direction).map(landing)
    };
    let (daemon, pane) = stepped.ok_or_else(|| {
        "this window is attached to no tabs to step through, so the keyboard stayed where it \
         was. A window whose daemons have not described a session yet looks like this, and so \
         does one whose tabs all closed."
            .to_string()
    })??;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Puts one pane where another one is, which is what dropping a row on a row means.
///
/// Which request that becomes is worked out here rather than by the shell, because it is a
/// question about where the two panes are and the mirror is what knows: two panes in one tab
/// exchange places, and a pane dropped on a row in another tab joins that tab behind it. The
/// person dragging made one decision, so there is one intent name for it and one rule.
///
/// A side settles it the other way: a pane dropped on another pane's edge goes to that side of
/// it whichever tab either is in, so it is always a move, and a move within one tab is how a
/// split changes direction.
///
/// The two panes may be on different machines. Each stays on its own, since a pane is a PTY its
/// daemon owns; what changes is where it sits in its tab's tree, which is worked out on the whole
/// tree when the place is beside another machine's pane (MIP-8, section 6).
pub(crate) fn arrange_pane(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    onto: &PaneId,
    side: Option<Side>,
) -> Result<(), Refusal> {
    let (from, near, to, cannot_place) = {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "this window is not following a daemon called {daemon}, so nothing was \
                 rearranged. Either it detached while this was in flight, or the request \
                 named a daemon this window does not have."
            ))
        })?;
        let from = poison::lock(&backend.mirror, "mirror").pane(pane).map(|held| held.tab.clone());
        let gone = |pane: &PaneId| {
            Refusal::Declined(format!(
                "no machine this window follows holds a pane called {pane}, so nothing was \
                 rearranged. Most likely it closed while this was in flight; `muster window` \
                 says which daemon holds each pane."
            ))
        };
        let from = from.ok_or_else(|| gone(pane))?;
        let (near, to) = session.locate(onto).ok_or_else(|| gone(onto))?;
        let cannot_place = session.tree_cannot_place(window, &to, daemon);
        (from, near, to, cannot_place)
    };
    let refused_by = |why: String| {
        Refusal::Declined(format!(
            "{why}, so {pane} was not put beside {onto}, which is on another machine. Every other \
             move still works on each machine's own panes."
        ))
    };
    if near != *daemon {
        let spot = spanning::Spot::Beside {
            pane: onto.clone(),
            side: side.unwrap_or(Side::Right),
            ratio: None,
        };
        if from != to {
            if let Some(why) = cannot_place {
                return Err(refused_by(why));
            }
            return arrive(window, daemon, &to, spot, &Arriving::Moved { pane: pane.clone() })
                .map(drop);
        }
        // Inside one tab nothing has to be made or moved between tabs, so no machine has to act:
        // the parts that answer are written, whichever machine runs the pane that moved.
        let change = match side {
            None => spanning::Change::Swap { pane: pane.clone(), with: onto.clone() },
            Some(_) => {
                spanning::Change::Place { pane: pane.clone(), daemon: daemon.clone(), at: spot }
            }
        };
        return rearrange(window, &to, &change)
            .unwrap_or_else(|| {
                Err(refused_by(cannot_place.unwrap_or_else(|| {
                    format!("the tab {to} is not kept as one tree by its machines")
                })))
            })
            .map(drop);
    }
    let intent = match side {
        None if from == to => BackendIntent::SwapPanes { pane: pane.clone(), with: onto.clone() },
        _ => BackendIntent::MovePane {
            pane: pane.clone(),
            to: MoveDestination::Beside {
                tab: to,
                pane: onto.clone(),
                side: side.unwrap_or(Side::Right),
            },
        },
    };
    submit(window, daemon, &intent, Keyboard::Follows).map(drop)
}

/// Closes a tab and everything in it.
///
/// The only verb here that ends more than it names, which is why it stays beside closing a pane
/// rather than beside renaming one: a tab this window is not showing is a tab whose panes nobody
/// can see, and there is no undo for what was running in them.
pub(crate) fn close_tab(window: WindowId, daemon: &DaemonId, tab: &TabId) -> Result<(), Refusal> {
    submit(window, daemon, &BackendIntent::CloseTab { tab: tab.clone() }, Keyboard::StaysPut)
        .map(drop)
}

/// Calls a tab what somebody wants to call it, on every machine it spans.
///
/// One generation for all of them, higher than any part has had, so every part adopts the name
/// and a part that misses it is renamed when its machine answers again (`catch_up_tab_names`).
/// The first refusal is the answer; the parts that did take the name keep it, and the catch-up
/// carries it to the rest.
pub(crate) fn rename_tab(window: WindowId, tab: &TabId, name: Option<&str>) -> Result<(), Refusal> {
    let (parts, generation) = {
        let session = poison::lock(&SESSION, "session");
        let mut parts = Vec::new();
        let mut newest = 0;
        for (daemon, backend) in &session.backends {
            if let Some(part) = poison::lock(&backend.mirror, "mirror").tab(tab) {
                parts.push(daemon.clone());
                newest = newest.max(part.generation);
            }
        }
        (parts, newest + 1)
    };
    if parts.is_empty() {
        return Err(Refusal::NotThere(format!(
            "no machine this window follows holds a tab called {tab}, so nothing was renamed. \
             `muster window` lists the tabs there are."
        )));
    }
    let mut refused = None;
    for daemon in parts {
        let name = name.map(str::to_string);
        let intent = BackendIntent::RenameTab { tab: tab.clone(), name, generation };
        if let Err(refusal) = submit(window, &daemon, &intent, Keyboard::StaysPut) {
            refused.get_or_insert(refusal);
        }
    }
    refused.map_or(Ok(()), Err)
}

pub(crate) fn set_tab_color(
    window: WindowId,
    tab: &TabId,
    value: Option<String>,
) -> Result<(), Refusal> {
    let (parts, generation) = {
        let mut session = poison::lock(&SESSION, "session");
        let parts = tab_color_parts(&session, tab);
        let newest =
            parts.iter().map(|(_, color)| color.generation).max().ok_or_else(|| {
                Refusal::NotThere(format!("no attached daemon holds the tab {tab}"))
            })?;
        let generation = newest
            .max(session.tab_color_generation)
            .checked_add(1)
            .ok_or_else(|| Refusal::Declined("tab color generation exhausted".to_string()))?;
        session.tab_color_generation = generation;
        (parts, generation)
    };
    let intent = BackendIntent::SetTabColor {
        tab: tab.clone(),
        color: muster_core::color::TabColor { generation, value },
    };
    let mut refused = None;
    for (daemon, _) in parts {
        if let Err(refusal) = submit(window, &daemon, &intent, Keyboard::StaysPut) {
            refused.get_or_insert(refusal);
        }
    }
    refused.map_or(Ok(()), Err)
}

/// Takes a pane out of whatever tab it is in and gives it one of its own.
///
/// Beside [`arrange_pane`] rather than inside it, because the two take different arguments and
/// mean different things to whoever asked: one names where the pane is going and one says it is
/// going nowhere in particular. What they share is the intent, and the adapter is where the two
/// destinations become one request.
///
/// No region and no keyboard move. The tab it makes is listed and not shown, and the keyboard
/// stays where it is, because pulling a pane out of a split is arranging the window rather than
/// going somewhere (`submit`).
pub(crate) fn move_pane_to_new_tab(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    name: Option<String>,
) -> Result<(), Refusal> {
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::NewTab { tab: mint_tab(), name, hidden: false },
    };
    submit(window, daemon, &intent, Keyboard::StaysPut).map(drop)
}

/// Takes a pane out of every window, its agent still running: a move into a tab of its own
/// that no window shows. A pane already hidden is left as it is.
///
/// Its tab rather than a flag on the pane, so that every pane is still in exactly one tab and
/// the daemon's restore and handover need nothing new; the tab it leaves closes if the pane was
/// its last, as any move out of a tab does. A window that leaves showing nothing opens a fresh
/// tab.
pub(crate) fn hide_pane(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
    if is_hidden(daemon, pane) {
        return Ok(());
    }
    let showing: Vec<WindowId> = {
        let mut session = poison::lock(&SESSION, "session");
        let showing: Vec<WindowId> = session
            .windows
            .opened()
            .into_iter()
            .filter(|shown| session.region_holding(*shown, daemon, pane).is_some())
            .collect();
        for shown in &showing {
            session.windows[*shown].hiding = true;
        }
        showing
    };
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::NewTab { tab: mint_tab(), name: None, hidden: true },
    };
    let hidden = submit(window, daemon, &intent, Keyboard::StaysPut).map(drop);
    // The daemon's events have reached the mirror by now, and may already have settled each
    // window on another thread; settling again finds the window full or the flag spent.
    for shown in showing {
        if hidden.is_ok() {
            settle_what_the_window_shows(shown);
        }
        poison::lock(&SESSION, "session").windows[shown].hiding = false;
    }
    hidden
}

/// Brings a hidden pane back into this window in the hidden tab that holds it, and puts the
/// keyboard on it when asked. A pane that is not hidden is only focused, when asked.
///
/// The whole tab as it was arranged, and never the pane alone: a helper sits in the tab its
/// maker's helpers share, and going to one is not asking to rearrange them. A pane somebody hid
/// by hand is alone in its hidden tab, and its daemon puts it back in the tab it left instead,
/// where that tab is still its to arrange: the hidden tab closes, and the pane shows wherever
/// that tab is shown.
pub(crate) fn show_pane(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    take_focus: bool,
) -> Result<(), Refusal> {
    if take_focus {
        return focus(window, daemon, pane);
    }
    if is_hidden(daemon, pane) {
        bring_back_tab_of(window, daemon, pane)?;
    }
    Ok(())
}

/// Brings the hidden tab holding a pane into this window, as its maker's helpers' tab when the
/// pane is a helper ([`bring_back`]).
fn bring_back_tab_of(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
    let found = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).and_then(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(pane).map(|held| (held.tab.clone(), held.maker.clone()))
        })
    };
    let Some((tab, maker)) = found else { return Ok(()) };
    let after = maker.as_ref().and_then(tab_of_pane);
    bring_back(window, &tab, maker.as_ref(), after.as_ref())?;
    settle_what_the_window_shows(window);
    Ok(())
}

/// Brings a hidden tab into this window whole, every machine's part of it, taking it from any
/// other window that held it.
///
/// `helpers_of` says it is that maker's helpers' tab. One only Muster has named is renamed after
/// the maker as it is called now, so a tab made for `otter` comes forward as `🤖 integrator's
/// helpers` once otter has been named; one a person renamed keeps their name. `after` is the tab
/// it opens just after, when this window holds that tab; otherwise it goes on the end.
fn bring_back(
    window: WindowId,
    tab: &TabId,
    helpers_of: Option<&PaneId>,
    after: Option<&TabId>,
) -> Result<(), Refusal> {
    let named = helpers_of.and_then(maker).map(|maker| making::helpers_tab(&maker.name));
    let parts: Vec<(DaemonId, Option<String>)> = {
        let mut session = poison::lock(&SESSION, "session");
        let parts = session
            .backends
            .iter()
            .filter_map(|(daemon, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let part = mirror.tab(tab).filter(|part| part.hidden)?;
                let name = named.clone().filter(|name| {
                    part.generation <= making::HELPERS_TAB_GENERATION
                        && part.label.as_ref() != Some(name)
                });
                Some((daemon.clone(), name))
            })
            .collect();
        let me = session.windows[window].name.clone();
        session.holding.give(tab, &me);
        for held in session.windows.values_mut() {
            if held.name != me {
                held.composition.let_go(tab);
            } else if let Some(after) = after {
                held.composition.hold_after(tab.clone(), after.clone());
            } else {
                held.composition.hold(tab.clone());
            }
        }
        parts
    };
    for (daemon, name) in parts {
        let intent = BackendIntent::SetTabHidden { tab: tab.clone(), hidden: false, name };
        submit(window, &daemon, &intent, Keyboard::StaysPut)?;
    }
    Ok(())
}

/// A tab on one machine that holds a helper of some maker (MIP-7).
struct HelpersTab {
    daemon: DaemonId,
    tab: TabId,
    hidden: bool,
    /// Whether every pane in it is that maker's helper.
    only_helpers: bool,
    /// Its first pane, for the keyboard to land on.
    first: Option<PaneId>,
}

/// Every tab holding a helper of `maker`, on every machine this window follows.
fn helpers_tabs(maker: &PaneId) -> Vec<HelpersTab> {
    let session = poison::lock(&SESSION, "session");
    let mut found = Vec::new();
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        for tab in mirror.tabs() {
            let panes: Vec<_> = mirror.panes().filter(|pane| pane.tab == tab.id).collect();
            let helper =
                |pane: &&muster_core::mirror::backend::Pane| pane.maker.as_ref() == Some(maker);
            if !panes.iter().any(helper) {
                continue;
            }
            found.push(HelpersTab {
                daemon: daemon.clone(),
                tab: tab.id.clone(),
                hidden: tab.hidden,
                only_helpers: panes.iter().all(helper),
                first: tab.local_members().first().map(|pane| (*pane).clone()),
            });
        }
    }
    found
}

/// Brings every hidden tab holding a helper of `maker` into this window, just after the tab
/// holding the maker, with its panes arranged as they were (MIP-7, section 5), and puts the
/// keyboard on the first helper when asked.
///
/// Whole tabs rather than one pane each, so that a helper hidden by hand comes forward in its own
/// tab and the shared one keeps its shape. Each is renamed for the maker as [`bring_back`] says,
/// and several come forward in the order they were found, each after the one before.
pub(crate) fn show_helpers(
    window: WindowId,
    maker: &PaneId,
    take_focus: bool,
) -> Result<(), Refusal> {
    let tabs = helpers_tabs(maker);
    if tabs.is_empty() {
        return Err(Refusal::NotThere(format!(
            "no machine this window follows holds a helper of {maker}, so nothing was shown. \
             `muster window` lists each helper under the pane that made it."
        )));
    }
    let mut after = tab_of_pane(maker);
    let mut brought: Vec<&TabId> = Vec::new();
    for part in tabs.iter().filter(|part| part.hidden) {
        if brought.contains(&&part.tab) {
            continue;
        }
        bring_back(window, &part.tab, Some(maker), after.as_ref())?;
        after = Some(part.tab.clone());
        brought.push(&part.tab);
    }
    settle_what_the_window_shows(window);
    let first = tabs.iter().find(|part| part.hidden).or(tabs.first());
    match first.and_then(|part| Some((&part.daemon, part.first.as_ref()?))) {
        Some((daemon, pane)) if take_focus => focus(window, daemon, pane),
        _ => Ok(()),
    }
}

/// Sends every tab that holds nothing but helpers of `maker` back out of every window, their
/// agents still running, and leaves a helper somebody moved into a tab of their own where it is.
///
/// Every pane in the tab rather than any, because a tab holding something else is somebody's
/// own arrangement, and hiding it would take that from them too. A maker with nothing on screen
/// to hide is answered Ok.
pub(crate) fn hide_helpers(window: WindowId, maker: &PaneId) -> Result<(), Refusal> {
    let parts: Vec<(DaemonId, TabId)> = helpers_tabs(maker)
        .into_iter()
        .filter(|part| !part.hidden && part.only_helpers)
        .map(|part| (part.daemon, part.tab))
        .collect();
    hide_tab_parts(window, &parts)
}

/// Takes a tab out of every window with every pane in it, their agents still running: each
/// machine holding part of it marks that part hidden, so the tab keeps its splits and its name,
/// and showing any of its panes brings it back whole. A tab already hidden is left as it is.
pub(crate) fn hide_tab(window: WindowId, tab: &TabId) -> Result<(), Refusal> {
    let parts: Vec<(DaemonId, TabId)> = {
        let session = poison::lock(&SESSION, "session");
        session
            .backends
            .iter()
            .filter(|(_, backend)| {
                poison::lock(&backend.mirror, "mirror").tab(tab).is_some_and(|held| !held.hidden)
            })
            .map(|(daemon, _)| (daemon.clone(), tab.clone()))
            .collect()
    };
    hide_tab_parts(window, &parts)
}

/// Marks each part hidden on the machine holding it, and settles every window that was showing
/// one, which opens a fresh tab in a window left with nothing.
fn hide_tab_parts(window: WindowId, parts: &[(DaemonId, TabId)]) -> Result<(), Refusal> {
    let showing: Vec<WindowId> = {
        let mut session = poison::lock(&SESSION, "session");
        let showing: Vec<WindowId> = session
            .windows
            .opened()
            .into_iter()
            .filter(|shown| {
                parts.iter().any(|(_, tab)| session.windows[*shown].composition.holds(tab))
            })
            .collect();
        for shown in &showing {
            session.windows[*shown].hiding = true;
        }
        showing
    };
    let mut hidden = Ok(());
    for (daemon, tab) in parts {
        let intent = BackendIntent::SetTabHidden { tab: tab.clone(), hidden: true, name: None };
        if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
            hidden = Err(refusal);
            break;
        }
    }
    for shown in showing {
        settle_what_the_window_shows(shown);
        poison::lock(&SESSION, "session").windows[shown].hiding = false;
    }
    hidden
}

/// Whether the pane is in a tab no window shows.
pub(crate) fn is_hidden(daemon: &DaemonId, pane: &PaneId) -> bool {
    poison::lock(&SESSION, "session").hidden(daemon, pane)
}

/// Whether any followed daemon holds a part of this tab that is hidden.
pub(crate) fn tab_is_hidden(tab: &TabId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.values().any(|backend| {
        poison::lock(&backend.mirror, "mirror").tab(tab).is_some_and(|held| held.hidden)
    })
}

/// Every closed pane a machine this window is attached to remembers for a reopen, newest first,
/// with the machine that remembers it.
pub(crate) fn closed_panes(window: WindowId) -> Vec<(DaemonId, ClosedPane)> {
    let now_ms = now_ms();
    let session = poison::lock(&SESSION, "session");
    let mut closed: Vec<(DaemonId, ClosedPane)> = Vec::new();
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        closed.extend(mirror.closed(now_ms).map(|pane| (daemon.id.clone(), pane.clone())));
    }
    closed.sort_by_key(|(_, pane)| std::cmp::Reverse(pane.closed_at_ms));
    closed
}

/// The closed pane a reopen naming none brings back in `window`: the newest closed while this
/// window showed it, or else the newest any machine it shows remembers. A helper its daemon
/// closed with its maker is passed over while anything else is remembered: it closed after its
/// maker, and comes back with it.
pub(crate) fn newest_closed(window: WindowId) -> Option<(DaemonId, ClosedPane)> {
    let mut closed = closed_panes(window);
    let session = poison::lock(&SESSION, "session");
    let closed_here = &session.windows[window].closed_here;
    let asked_closed = |pane: &ClosedPane| !pane.closed_with_maker;
    let here = closed
        .iter()
        .position(|(_, pane)| asked_closed(pane) && closed_here.contains(&pane.id))
        .or_else(|| closed.iter().position(|(_, pane)| asked_closed(pane)));
    drop(session);
    (!closed.is_empty()).then(|| closed.remove(here.unwrap_or(0)))
}

/// Notes which window showed a pane its daemon has just said it remembers closing. Asked before
/// the close is reconciled, while a window still holds the pane's tab.
fn note_closed_in(daemon: &DaemonId, pane: &PaneId) {
    let now_ms = now_ms();
    let mut session = poison::lock(&SESSION, "session");
    let mut remembered = BTreeSet::new();
    let mut tab = None;
    for (id, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        for closed in mirror.closed(now_ms) {
            remembered.insert(closed.id.clone());
            if id == daemon && closed.id == *pane {
                tab = Some(closed.tab.clone());
            }
        }
    }
    let showing = tab.and_then(|tab| session.window_holding(&tab));
    for window in session.windows.values_mut() {
        window.closed_here.retain(|closed| remembered.contains(closed));
    }
    if let Some(window) = showing {
        session.windows[window].closed_here.insert(pane.clone());
    }
}

/// Now, in milliseconds since 1970, as a daemon's clock says when a closed pane's time is up.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// A name for a tab this window is about to ask for, unique across every machine it shows.
pub(crate) fn mint_tab() -> TabId {
    let minter = Arc::clone(&poison::lock(&SESSION, "session").minter);
    poison::lock(&minter, "minter").tab()
}

/// Puts a pane into a Muster tab, grouping its machine into that tab if it is not in it yet.
///
/// Stage four of MIP-2, from the outside: the request that makes a tab hold a laptop pane beside
/// a devenv pane. The pane stays on its machine - it is a process - and what moves is which tab
/// it belongs to, which is Muster's to decide because a tab is a grouping Muster made.
///
/// Refused for a tab this window does not hold, which is the only check worth making here: the
/// adapter works out whether this machine already has a half of it, and both answers are ordinary.
///
/// No keyboard move, on the same terms as every other arrangement: putting an agent somewhere is
/// not going there, and taking the keyboard would interrupt whatever is being typed.
pub(crate) fn move_pane_to_tab(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    tab: &TabId,
) -> Result<(), Refusal> {
    {
        let session = poison::lock(&SESSION, "session");
        if session.windows[window].composition.tab(tab).is_none() {
            return Err(Refusal::NotThere(format!(
                "this window holds no tab called {tab}, so {pane} was not moved. Either it \
                 closed while this was in flight, or the name came from another window - \
                 `muster window` lists the tabs this one holds."
            )));
        }
    }
    // A tab spanning machines, or one this pane's machine is new to, takes it as a column at the
    // right of its whole tree, where a second machine's region used to go. A tab on this pane's
    // machine alone is that machine's tree, and its daemon puts the pane beside its last one.
    let through_tree = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        let held = session.windows[window].composition.tab(tab);
        let already_in =
            mirror(daemon).and_then(|held| held.pane(pane)).is_some_and(|held| held.tab == *tab);
        let without_tiles = mirror(daemon)
            .and_then(|held| held.tab(tab))
            .is_some_and(|layout| layout.copy.root.is_none());
        if already_in && without_tiles {
            return Ok(());
        }
        let use_tree = held.is_some_and(|held| {
            without_tiles
                || spanning::spans(held, mirror)
                || !held.daemons().any(|machine| machine == daemon)
        });
        drop(mirrors);
        !already_in && use_tree && session.tree_cannot_place(window, tab, daemon).is_none()
    };
    if through_tree {
        let moved = Arriving::Moved { pane: pane.clone() };
        return arrive(window, daemon, tab, spanning::Spot::Column, &moved).map(drop);
    }
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::Tab { tab: tab.clone() },
    };
    submit(window, daemon, &intent, Keyboard::StaysPut).map(drop)
}

/// Brings a named tab on screen, landing the keyboard on its first pane.
///
/// The mouse's half of what `next_tab` does with the keyboard, through the same [`landing`]
/// rule so that the two agree about where a tab is entered.
pub(crate) fn focus_tab(window: WindowId, tab: &TabId) -> Result<(), String> {
    if reopened_for(window, tab, tab.as_str()) {
        return Ok(());
    }
    let found = {
        let session = poison::lock(&SESSION, "session");
        match session.roster(window, &session.view(window)).tabs().find(|held| &held.id == tab) {
            Some(held) => landing(held),
            None => Err(format!(
                "this window holds no tab called {tab}, so the keyboard stayed where it was. \
                 Most likely it closed while the click was in flight."
            )),
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Hands a tab to a window: this one when `to` is empty, or another by pid or by name.
///
/// A write to the record every window shares, so any window can make it and none has to be
/// asked. The window that had the tab hears the record move and lets it go; the one that has it
/// now hears the same and lists it. This one acts at once on its own half, because it may be
/// either of them.
///
/// Brought here by naming no window, the tab comes on screen, because whoever asked is looking at
/// this window. Moved to a window by name - this one included - it joins the end of that window's
/// list without coming on screen: a CLI outside every pane sends it to whichever window answers
/// first, so what it does cannot depend on which window that was.
pub(crate) fn move_tab(window: WindowId, tab: Option<TabId>, to: &str) -> Result<(), Refusal> {
    let bring_here = to.is_empty();
    let tab = {
        let mut session = poison::lock(&SESSION, "session");
        let tab = match tab {
            Some(tab) => tab,
            None => session.windows[window].composition.showing().cloned().ok_or_else(|| {
                Refusal::Declined(
                    "this window is showing no tab, so there was none to move. Name one with \
                     --tab."
                        .to_string(),
                )
            })?,
        };
        let described = session
            .backends
            .values()
            .any(|backend| poison::lock(&backend.mirror, "mirror").tab(&tab).is_some());
        if bring_here && !described {
            return Err(Refusal::NotThere(format!(
                "no daemon this window is following holds a tab called {tab}, so nothing was \
                 moved. `muster window` lists the tabs there are."
            )));
        }
        // A move naming its window is a write to the record every window shares, so a tab on a
        // machine this window does not follow can still be sent: the record says it exists.
        let known = described || session.holding.holders().holder(&tab).is_some();
        if !known {
            return Err(Refusal::NotThere(format!(
                "no window knows a tab called {tab}, so nothing was moved. `muster window` lists \
                 the tabs there are."
            )));
        }
        let to = session.holding.destination(
            &session.windows[window].name,
            &session.windows[session.front].name,
            to,
        )?;
        let from = session.holding.holders().holder(&tab).map(ToString::to_string);
        session.holding.give(&tab, &to);
        log::info(
            "tab.moved",
            fields! {
                "tab" => tab.to_string(),
                "from" => from.unwrap_or_default(),
                "to" => to.to_string(),
            },
        );
        // Every window here acts on its own half at once, since either end may be one of them.
        for held in session.windows.values_mut() {
            if held.name == to && !held.is_closed() {
                held.composition.hold(tab.clone());
            } else {
                held.composition.let_go(&tab);
            }
        }
        tab
    };
    reconcile_every_daemon();
    if bring_here {
        return focus_tab(window, &tab).map_err(Refusal::Declined);
    }
    publish("move_tab");
    Ok(())
}

/// Why a pane in another window's tab was not shown here.
fn taken_elsewhere(pane: &PaneId, tab: &TabId, window: &WindowName) -> Refusal {
    Refusal::Declined(format!(
        "{pane} is in {tab}, which is in another window ({window}), so the keyboard stayed where \
         it was. Showing it here would take its terminals from that window."
    ))
}

/// Asks the shell for a window on behalf of somebody outside the app: a new one, or a closed one
/// by name, or the most recently closed when the name is empty.
pub(crate) fn ask_for_window(ask: &crate::proto::AskForWindow, gone_to: bool) {
    log::info(
        "window.asked_for",
        fields! {
            "window" => &ask.name,
            "show" => &ask.show,
            "fresh" => ask.fresh.to_string(),
            "any" => ask.any.to_string(),
            "daemon" => &ask.daemon,
            "tab" => &ask.tab,
        },
    );
    ffi::emit(&Event::new(event::Payload::ReopenWindow(ReopenWindow {
        name: ask.name.clone(),
        // Already gone to when a window was open (`handler::ask_for_window`); otherwise the
        // window the shell opens goes there.
        show: if gone_to { String::new() } else { ask.show.clone() },
        fresh: ask.fresh,
        any: ask.any,
        daemon: ask.daemon.clone(),
        tab: ask.tab.clone(),
    })));
}

/// Whether any window of this app has opened and not closed.
pub(crate) fn a_window_is_open() -> bool {
    !poison::lock(&SESSION, "session").windows.opened().is_empty()
}

/// Why a fresh window cannot be opened onto `daemon` or `tab`, if it cannot: the app follows no
/// machine by that name and is not attaching one, or no machine it follows holds that tab. A
/// machine still attaching is accepted: the window opens empty, and asks it for a tab once it
/// answers.
pub(crate) fn cannot_open_onto(daemon: &str, tab: &str) -> Option<String> {
    if !daemon.is_empty() {
        let followed: Vec<String> = {
            let session = poison::lock(&SESSION, "session");
            session.backends.keys().map(ToString::to_string).collect()
        };
        if !followed.iter().any(|id| id == daemon) && !is_attaching(&DaemonId::new(daemon)) {
            return Some(format!(
                "this Muster follows no machine called {daemon}, so no window was opened. It \
                 follows: {}. `muster window` lists them.",
                followed.join(", ")
            ));
        }
    }
    if !tab.is_empty() && daemon_holding_tab(&TabId::new(tab)).is_none() {
        return Some(format!(
            "no machine this Muster follows holds a tab called {tab}, so no window was opened. \
             `muster window` lists the tabs there are."
        ));
    }
    if !tab.is_empty() {
        let session = poison::lock(&SESSION, "session");
        let holder = session.window_holding(&TabId::new(tab));
        if let Some(holder) = holder
            && session.windows[holder].composition.tabs().count() == 1
        {
            let name = session.windows[holder].name.to_string();
            return Some(format!(
                "{tab} is the only tab {name} holds, so no window was opened: taking it would \
                 leave {name} showing nothing. It is already in a window of its own."
            ));
        }
    }
    None
}

/// The request that goes to a pane or a tab by name, whichever it names.
pub(crate) fn going_to(name: &str) -> request::Payload {
    let tab = TabId::new(name);
    if daemon_holding_tab(&tab).is_some() {
        request::Payload::FocusTab(crate::proto::FocusTab {
            tab_id: name.to_string(),
            ..crate::proto::FocusTab::default()
        })
    } else {
        request::Payload::FocusPane(crate::proto::FocusPane {
            pane_id: name.to_string(),
            ..crate::proto::FocusPane::default()
        })
    }
}

/// Asks for a closed window to be opened again when going somewhere means going into it.
///
/// A closed window keeps its tabs and their agents keep running, so a notification about one of
/// them, or `muster tab focus` naming one, is somebody going to that window. Says whether it
/// asked. An open window's tab never reaches here from a caller - [`resolve`] sends it to that
/// window - and one that does is refused further on, since showing it here would take its
/// terminals.
fn reopened_for(window: WindowId, tab: &TabId, show: &str) -> bool {
    let holder = {
        let session = poison::lock(&SESSION, "session");
        let Some(holder) = session.holding.elsewhere(&session.windows[window].name, tab).cloned()
        else {
            return false;
        };
        if session.holding.open_here().contains(&holder.name) {
            return false;
        }
        holder
    };
    if !poison::lock(&SESSION, "session").holding.ask_to_reopen(&holder.name) {
        log::info(
            "window.reopen.already_asked",
            fields! { "window" => holder.name.to_string(), "show" => show },
        );
        return true;
    }
    log::info(
        "window.reopen.asked",
        fields! { "window" => holder.name.to_string(), "show" => show },
    );
    ffi::emit(&Event::new(event::Payload::ReopenWindow(ReopenWindow {
        name: holder.name.to_string(),
        show: show.to_string(),
        ..ReopenWindow::default()
    })));
    true
}

/// Puts the keyboard on the pane at `place` in the window's pane order.
///
/// What `muster focus --place` asks for, with a number read off `muster window`, so it is
/// resolved as that number was printed and never through what the chords are naming. Taking a
/// half-typed chord back is the handler's, as for any request that changes something: a script
/// moving the keyboard is not the second press of a chord somebody began.
pub(crate) fn focus_pane_at(window: WindowId, place: usize) -> Result<(), String> {
    let found = {
        let session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        match roster.at(place) {
            Some(pane) => Ok((pane.key.daemon.clone(), pane.key.pane.clone())),
            None => Err(nothing_numbered(&roster, &Numbering::Panes, place)),
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Puts the keyboard on whatever the numbered chord `press` names.
///
/// What ⌘1 to ⌘9 mean. A press past the last tab or pane is refused by name rather than clamped
/// to the last: a chord that lands somewhere different every time a pane opens is worse than a
/// chord that does nothing until there is something to do it to.
///
/// The same request means the second press as readily as the first, and which one it is
/// depends on what the press before it did. That state is paid for here rather than in the shell because on macOS a menu item cannot hold
/// two-stage state - the round trip into this side is the only place both presses meet.
///
/// **Reaching a tab acts immediately.** ⌘2 goes to the second tab there and then, landing
/// through the same [`landing`] rule a click on a caption and `next_tab` use, so three ways of
/// entering a tab agree about where you arrive. A chord that did nothing until the next one
/// arrived would be indistinguishable from a dead key, and if the tab was all that was wanted
/// you are already there.
///
/// No `landing` step for a pane, unlike a tab: a pane names itself, where a tab has to
/// nominate one of its own. Reaching a tab nothing is showing still works either way, because
/// [`focus`] surfaces the tab holding the pane.
pub(crate) fn press_numbered_chord(window: WindowId, press: usize) -> Result<(), String> {
    let found = {
        let mut session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        let numbering = session.numbering(window, &roster);
        if let Some(landing) = roster.numbered(&numbering, press) {
            let pane = landing.pane();
            let found = (pane.key.daemon.clone(), pane.key.pane.clone());
            // Set from the landing either way, so that a press onto a pane starts the next one
            // over: three ⌘2s are the second tab, its second pane, and the second tab again.
            session.windows[window].armed = landing.named();
            Ok(found)
        } else {
            session.windows[window].armed = None;
            Err(nothing_numbered(&roster, &numbering, press))
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// What `focus_asking` goes to: the most urgent of what asks for somebody - a pane, or a group
/// where a message waits for the human - in whichever window it is.
pub(crate) fn most_urgent_asking() -> Option<Asker> {
    let session = poison::lock(&SESSION, "session");
    session.attention.asking().into_iter().map(|(asker, _)| asker).next()
}

/// How long a daemon has to answer a request the window makes of its messaging as the human. A
/// delete of a group kept elsewhere waits on that machine as well.
const AS_HUMAN_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Asks `daemon`'s messaging something as the human, as their own shell would, and says what
/// came of it: refused in the daemon's own words, which name the command that gets past it.
pub(crate) fn ask_as_human(
    daemon: &DaemonId,
    request: muster_daemon_proto::msg_request::Request,
) -> Result<(), Refusal> {
    answer_as_human(daemon, request).map(|_| ())
}

/// [`ask_as_human`], answered with what the daemon's messaging said: whom a post reached, the
/// entries a log holds.
pub(crate) fn answer_as_human(
    daemon: &DaemonId,
    request: muster_daemon_proto::msg_request::Request,
) -> Result<muster_daemon_proto::MsgAnswer, Refusal> {
    let pending = send_as_human(daemon, request)?;
    // Waited on with the session let go: the daemon may be carrying it to another machine.
    let answer = pending.wait(AS_HUMAN_PATIENCE).map_err(|why| Refusal::Unanswered {
        detail: format!(
            "{daemon} did not answer ({why}); it may still have done it, in which case the \
             group leaves the window's list of the human's groups"
        ),
        made: None,
    })?;
    answered_as_human(answer)
}

/// Sends `daemon`'s messaging a request as the human, for the caller to wait on.
fn send_as_human(
    daemon: &DaemonId,
    request: muster_daemon_proto::msg_request::Request,
) -> Result<muster_daemon_client::control::Pending, Refusal> {
    let pending = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(Refusal::Declined(format!(
                "this window is attached to no daemon called {daemon}, so nothing was asked of \
                 its messages. The group came from a list that daemon sent; it may have \
                 detached since."
            )));
        };
        backend.follower.as_human(request)
    };
    pending.ok_or_else(|| {
        Refusal::Declined(format!(
            "{daemon} is not connected, so nothing was sent; it is reconnecting on its own"
        ))
    })
}

/// What the daemon's messaging answered a request made as the human: its answer, or its refusal
/// in its own words, which name the command that gets past it.
///
/// A daemon that carried the request to the machine keeping the group and heard nothing back
/// refuses it as `unanswered`: it may have been done there. That is the same doubt as this
/// window hearing nothing from its own daemon, so it is answered the same way, and a post is
/// settled from the group's log rather than offered to be sent again.
pub(crate) fn answered_as_human(
    answer: muster_daemon_proto::Answer,
) -> Result<muster_daemon_proto::MsgAnswer, Refusal> {
    match answer.outcome() {
        muster_daemon_proto::Outcome::Done | muster_daemon_proto::Outcome::AlreadySo => {
            Ok(match answer.detail {
                Some(muster_daemon_proto::answer::Detail::Msg(msg)) => msg,
                _ => muster_daemon_proto::MsgAnswer::default(),
            })
        }
        _ => match answer.detail {
            Some(muster_daemon_proto::answer::Detail::Msg(msg)) if msg.refusal == "unanswered" => {
                Err(Refusal::Unanswered { detail: answer.reason, made: None })
            }
            // The window holds a group the human is no longer in: deleted, or left from
            // somewhere else.
            Some(muster_daemon_proto::answer::Detail::Msg(msg))
                if msg.refusal == "no_such_group" || msg.refusal == "not_a_member" =>
            {
                Err(Refusal::NotThere(answer.reason))
            }
            _ => Err(Refusal::Declined(answer.reason)),
        },
    }
}

/// Why a numbered chord reached nothing, said in the terms of whatever it was counting.
///
/// One refusal per branch rather than one for all three, because "this window holds 2 panes"
/// in front of somebody whose ⌘9 was asking about tabs sends them looking in the wrong place.
fn nothing_numbered(roster: &Roster, numbering: &Numbering, place: usize) -> String {
    match numbering {
        Numbering::Panes => format!(
            "this window holds {} panes, so there is no pane {place} to go to and the keyboard \
             stayed where it was.",
            roster.panes().filter(|pane| pane.place != 0).count()
        ),
        Numbering::Tabs => format!(
            "this window holds {} tabs, so there is no tab {place} to go to and the keyboard \
             stayed where it was. ⌘1 to ⌘9 name tabs, and the press after one names a pane \
             inside it.",
            roster.numbered_tabs().count()
        ),
        Numbering::PanesIn(key) => {
            let held = roster.tabs().find(|tab| &tab.id == key).map_or(0, |tab| tab.panes.len());
            format!(
                "{key} holds {held} panes, so there is no pane {place} in it and the keyboard \
                 stayed where it was. This was the second press of a chord, so \
                 the number was counting inside that tab rather than down the whole window."
            )
        }
    }
}

/// Forgets a tab a numbered chord had named, and says so on the way out.
///
/// Called for every request that changes anything, so that the second half of a numbered
/// chord has to be the very next thing that happens. See [`crate::handler`] for the rule, and
/// why it is one line there rather than a list of callers here.
///
/// Announces rather than only forgetting, because forgetting moves the numbers back onto the
/// tabs and the sidebar is drawing them. Most of the requests that land here - a keystroke, a
/// close, a drag - never publish, so an arm dropped silently would leave a list of numbers
/// nothing can press. It runs at most once per armed chord: the second call finds nothing, and
/// answers false.
pub(crate) fn disarm(window: WindowId) -> bool {
    let held = {
        let mut session = poison::lock(&SESSION, "session");
        session.windows[window].armed.take().is_some()
    };
    if held {
        announce_roster(window);
    }
    held
}

/// [`announce_roster`] for every open window, after something changed what every roster says.
pub(crate) fn announce_rosters() {
    let windows = poison::lock(&SESSION, "session").windows.opened();
    for window in windows {
        announce_roster(window);
    }
}

/// Says what exists and what reaches it, without settling anything else.
///
/// The narrow half of [`publish`], for the callers that have changed which rows carry numbers
/// and nothing else. Going through `publish` would reconcile every daemon and save the
/// composition on a keystroke, which is a lot of work to say that a number moved.
pub(crate) fn announce_roster(window: WindowId) {
    let _publishing = poison::lock(&PUBLISHING, "publishing");
    let (roster, numbering, message) = {
        let mut session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        let numbering = session.numbering(window, &roster);
        let message = convert::roster(&roster, &numbering, &machine_colors());
        let announced = &mut session.windows[window];
        let unseen = announced.sent.roster(&message);
        (roster, numbering, unseen.then(|| (announced.name.clone(), message)))
    };
    let Some((name, message)) = message else { return };
    // The same line `publish` writes, because the question a run log has to answer about this
    // is "which rows carried numbers, and when" - and half the answers arriving on a line that
    // says nothing would make the log worse than no log for exactly the feature it is for.
    log::info(
        "roster.numbering",
        fields! {
            "numbering" => describe_numbering(&numbering),
            "window" => name.to_string(),
            "tabs" => roster.tabs().count().to_string(),
            "panes" => roster.panes().count().to_string(),
        },
    );
    ffi::emit(&Event::new(event::Payload::RosterChanged(message)).for_window(name.as_str()));
}

/// One numbering, as a log line says it.
fn describe_numbering(numbering: &Numbering) -> String {
    match numbering {
        Numbering::Panes => "panes".to_string(),
        Numbering::Tabs => "tabs".to_string(),
        Numbering::PanesIn(key) => format!("panes in {key}"),
    }
}

/// Where the keyboard lands when a tab is shown.
///
/// The tab's first pane in the roster's own order, so that going to a tab and reading its
/// rows agree about which one comes first. The daemon keeps no focus to ask instead: where
/// this window's keyboard goes is this window's to decide.
///
/// Names the pane rather than focusing it, because [`focus`] takes the session lock and every
/// caller here is holding it.
fn landing(tab: &RosterTab) -> Result<(DaemonId, PaneId), String> {
    let pane = tab.panes.first().ok_or_else(|| {
        format!(
            "{} holds no panes, so there is nothing for the keyboard to land on. Most likely \
             they closed while this was in flight.",
            tab.id
        )
    })?;
    Ok((pane.key.daemon.clone(), pane.key.pane.clone()))
}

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
    let session = poison::lock(&SESSION, "session");
    session.windows[window].composition.focused_region()?.pane.clone()
}

/// Puts each pane's id in place of a name somebody typed for it (`otter`, `otter@devenv`), among
/// every pane on every machine this app follows, before anything else reads the request.
///
/// Text that is already an id, or that no pane answers to, is left as it was, so every refusal
/// for an unknown pane still says what it did. Refused only when a name means more than one pane.
pub(crate) fn address_panes(payload: &mut request::Payload) -> Result<(), String> {
    address(&mut crate::proto::typed_panes(payload))
}

/// [`address_panes`], for panes typed anywhere else.
pub(crate) fn address(typed: &mut [&mut String]) -> Result<(), String> {
    // Copied out so the session is not held while every typed name is read against them.
    struct Held {
        pane: String,
        name: String,
        callsign: Option<String>,
        machine: String,
        former: Vec<String>,
    }
    if typed.iter().all(|pane| pane.is_empty()) {
        return Ok(());
    }
    let session = poison::lock(&SESSION, "session");
    let mut held: Vec<Held> = Vec::new();
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        held.extend(mirror.panes().filter_map(|pane| {
            Some(Held {
                pane: pane.id.to_string(),
                name: muster_core::roster::pane_name(pane)?.to_string(),
                callsign: pane.callsign.clone().filter(|word| !word.is_empty()),
                machine: daemon.to_string(),
                former: pane.former_names.clone(),
            })
        }));
    }
    drop(session);
    let candidates: Vec<Candidate<'_>> = held
        .iter()
        .map(|held| Candidate {
            pane: &held.pane,
            name: Some(&held.name),
            callsign: held.callsign.as_deref(),
            machine: &held.machine,
            former: &held.former,
        })
        .collect();
    for pane in typed.iter_mut() {
        match pane_address::resolve(pane, &candidates) {
            Address::Pane(id) => **pane = id,
            Address::AsTyped => {}
            Address::Ambiguous(why) | Address::Renamed(why) => return Err(why),
        }
    }
    Ok(())
}

/// Tells each followed daemon the callsigns every other one holds, or remembers for a pane a
/// reopen can bring back, for the next pane it makes to be drawn none of them: `otter` then
/// means one pane wherever it is typed, and `otter@devenv` is needed only for panes made while
/// their machines were not both followed.
fn share_callsigns() {
    let now_ms = now_ms();
    let held: Vec<(Arc<dyn BackendChannel>, BTreeSet<String>)> = {
        let session = poison::lock(&SESSION, "session");
        session
            .backends
            .values()
            .map(|backend| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let open = mirror.panes().filter_map(|pane| pane.callsign.clone());
                let remembered = mirror.closed(now_ms).map(|closed| closed.callsign.clone());
                let callsigns = open.chain(remembered).filter(|callsign| !callsign.is_empty());
                let callsigns = callsigns.collect();
                (Arc::clone(&backend.channel), callsigns)
            })
            .collect()
    };
    for (at, (channel, _)) in held.iter().enumerate() {
        let elsewhere: BTreeSet<&String> = held
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != at)
            .flat_map(|(_, (_, callsigns))| callsigns)
            .collect();
        channel.callsigns_elsewhere(elsewhere.into_iter().cloned().collect());
    }
}

/// Which daemon holds the pane Muster calls this, if any followed one does.
///
/// What lets a caller name a pane and nothing else. A name is unique across every attached
/// machine, so saying which machine holds it would be asking for something the caller has no
/// way to know and no reason to.
pub(crate) fn daemon_holding(pane: &PaneId) -> Option<DaemonId> {
    locate(pane).map(|(daemon, ..)| daemon)
}

/// A pane as the maker of a new one, named as the agent list names it, or none when no machine
/// holds it. A pane from a daemon before words, which nobody named, goes by its id.
pub(crate) fn maker(pane: &PaneId) -> Option<Maker> {
    let session = poison::lock(&SESSION, "session");
    let (daemon, _) = session.locate(pane)?;
    let mirror = poison::lock(&session.backends.get(&daemon)?.mirror, "mirror");
    let held = mirror.pane(pane)?;
    let name = muster_core::roster::pane_name(held).unwrap_or(pane.as_str()).to_string();
    Some(Maker { pane: pane.clone(), name })
}

/// Why a pane `carrier` runs cannot go into `tab` beside another machine's pane, or `None` when
/// it can ([`Session::tree_cannot_place`]).
pub(crate) fn tree_cannot_place(
    window: WindowId,
    tab: &TabId,
    carrier: &DaemonId,
) -> Option<String> {
    poison::lock(&SESSION, "session").tree_cannot_place(window, tab, carrier)
}

/// The tab a pane is in, on whichever machine holds it.
pub(crate) fn tab_of_pane(pane: &PaneId) -> Option<TabId> {
    locate(pane).map(|(_, tab)| tab)
}

/// This window's name, as the record of which window holds each tab spells it.
pub(crate) fn window_name(window: WindowId) -> String {
    poison::lock(&SESSION, "session").windows[window].name.to_string()
}

/// Target window and optional calling pane metadata for `muster open`.
#[derive(Debug, Clone)]
pub(crate) struct OpenUrlContext {
    pub window: String,
    pub daemon_id: String,
    pub pane_id: String,
    pub source: String,
}

/// Resolves an open window and the calling pane's human-readable label for `muster open`.
pub(crate) fn open_url_context(
    window: WindowId,
    from_pane: &str,
) -> Result<OpenUrlContext, String> {
    let session = poison::lock(&SESSION, "session");
    let target = if !session.windows[window].is_closed() {
        window
    } else if !session.windows[session.front].is_closed() {
        session.front
    } else {
        let Some(open) =
            session.windows.iter().find_map(|(id, state)| (!state.is_closed()).then_some(id))
        else {
            return Err("no Muster window is open to handle `muster open`".to_string());
        };
        open
    };
    let window_name = session.windows[target].name.to_string();
    let (daemon_id, pane_id, source) = if from_pane.is_empty() {
        (String::new(), String::new(), String::new())
    } else {
        let pane_key = PaneId::new(from_pane);
        match session.locate(&pane_key) {
            Some((daemon, _)) => {
                let remote = session.remote(&daemon);
                let label = session
                    .backends
                    .get(&daemon)
                    .and_then(|backend| {
                        let mirror = poison::lock(&backend.mirror, "mirror");
                        mirror.pane(&pane_key).map(|pane| {
                            pane.name
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .or_else(|| pane.callsign.as_deref().filter(|s| !s.is_empty()))
                                .unwrap_or(from_pane)
                                .to_string()
                        })
                    })
                    .unwrap_or_else(|| from_pane.to_string());
                let source = if remote { format!("{label}@{daemon}") } else { label };
                (daemon.to_string(), from_pane.to_string(), source)
            }
            // Never echo an unrecognized caller-supplied `MUSTER_PANE` string into the UI notice.
            None => (String::new(), String::new(), String::new()),
        }
    };
    Ok(OpenUrlContext { window: window_name, daemon_id, pane_id, source })
}

/// Brings one of this process's windows to the front, because somebody went to one of its tabs
/// from somewhere else.
pub(crate) fn raise(window: WindowId) {
    let name = window_name(window);
    ffi::emit(&Event::new(event::Payload::RaiseWindow(RaiseWindow {})).for_window(name));
}

pub(crate) fn plugin_actions(window: WindowId) -> Vec<crate::proto::OmniBarPluginAction> {
    let session = poison::lock(&SESSION, "session");
    let mut actions = Vec::new();
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        actions.extend(mirror.plugin_actions().iter().map(|action| {
            crate::proto::OmniBarPluginAction {
                id: action.id.clone(),
                title: if action.title.is_empty() {
                    action.id.clone()
                } else {
                    action.title.clone()
                },
                daemon_id: daemon.id.to_string(),
                source_title: backend.remote_host.clone().unwrap_or_else(|| daemon.id.to_string()),
            }
        }));
    }
    actions
}

/// The unified action catalog for a window: built-in `core.<binding>` actions followed by every
/// attached daemon's Lua `<plugin>.<id>` actions.
pub(crate) fn catalog_actions(window: WindowId) -> Vec<crate::proto::CatalogAction> {
    use muster_core::input::Action;
    use muster_core::mirror::backend::PluginPaneUse;

    let mut actions: Vec<crate::proto::CatalogAction> = Action::catalog()
        .into_iter()
        .map(|action| crate::proto::CatalogAction {
            id: action.id,
            title: action.title,
            daemon_id: String::new(),
            source_title: "core".to_string(),
            takes_pane: action.takes_pane,
            needs_window: action.needs_window,
        })
        .collect();
    let session = poison::lock(&SESSION, "session");
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        let source_title = backend.remote_host.clone().unwrap_or_else(|| daemon.id.to_string());
        actions.extend(mirror.plugin_actions().iter().map(|action| {
            let listed = muster_core::input::CatalogAction::plugin(
                &action.id,
                &action.title,
                &daemon.id.to_string(),
                action.pane != PluginPaneUse::None,
                action.interactive,
            );
            crate::proto::CatalogAction {
                id: listed.id,
                title: listed.title,
                daemon_id: listed.daemon_id,
                source_title: source_title.clone(),
                takes_pane: listed.takes_pane,
                needs_window: listed.needs_window,
            }
        }));
    }
    actions
}

/// Runs a plugin's action for the person at `window`, or for a `program`, and says which daemon
/// ran it: the one that answers to what it asks.
pub(crate) fn run_plugin_action(
    window: WindowId,
    asked: &crate::proto::RunAction,
    program: bool,
    caller_pane: Option<&PaneId>,
) -> Result<(DaemonId, PluginActionStep), Refusal> {
    use muster_core::mirror::backend::PluginPaneUse;

    let keybinding = asked.daemon_id.is_empty();
    let selected = (!asked.pane.is_empty()).then(|| PaneId::new(&asked.pane));
    let fallback = if keybinding && selected.is_none() { first_local_daemon(window) } else { None };
    let (daemon, channel, pane) = {
        let session = poison::lock(&SESSION, "session");
        let daemon = if !keybinding {
            Some(DaemonId::new(&asked.daemon_id))
        } else if let Some(pane) = &selected {
            session.locate(pane).map(|(daemon, _)| daemon)
        } else {
            fallback
        };
        let Some(daemon) = daemon else {
            return Err(Refusal::Declined("no daemon holds the pane for this action".to_string()));
        };
        let Some(backend) = session.backends.get(&daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        let action = mirror.plugin_actions().iter().find(|action| action.id == asked.action);
        let Some(action) = action.filter(|_| mirror.health() == Health::Connected) else {
            return Err(Refusal::Declined(format!(
                "action {} is unavailable on {daemon}; `muster action list` lists available actions",
                asked.action
            )));
        };
        let pane = selected.clone().filter(|_| action.pane != PluginPaneUse::None);
        if action.pane == PluginPaneUse::Required && pane.is_none() {
            return Err(Refusal::Declined(format!(
                "action {} needs a focused pane on {daemon}",
                asked.action,
            )));
        }
        let channel = Arc::clone(&backend.channel);
        (daemon, channel, pane)
    };
    // For window invocations (keybinding or omni bar), the focused pane is the caller's, whether
    // or not the action acts on it. Over the command socket, the caller sits in `from_pane`.
    let caller_pane = if program { caller_pane } else { selected.as_ref() };
    let caller = match (program, keybinding) {
        (true, _) => ActionCaller::Program,
        (false, true) => ActionCaller::Key,
        (false, false) => ActionCaller::OmniBar,
    };
    let step = channel.run_plugin_action(
        &asked.action,
        &asked.args_json,
        pane.as_ref(),
        caller_pane,
        caller,
    )?;
    Ok((daemon, step))
}

/// Gives a plugin's action on `daemon` the person's answer to what it asked.
pub(crate) fn answer_plugin_prompt(
    daemon: &DaemonId,
    id: u64,
    answer: PluginAnswer,
) -> Result<PluginActionStep, Refusal> {
    let channel = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        Arc::clone(&backend.channel)
    };
    channel.answer_plugin_prompt(id, answer)
}

/// The daemon this window's keyboard is on.
///
/// What a request naming no daemon means, for the same reason an empty pane id means the
/// focused pane: a menu item is about what is in front of the user and has nothing else to
/// say.
pub(crate) fn focused_daemon(window: WindowId) -> Option<DaemonId> {
    let session = poison::lock(&SESSION, "session");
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
        .flat_map(MusterTab::regions)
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

/// Whether a daemon is being attached and has not yet failed to be: one worth waiting for.
fn on_its_first_attempt(daemon: &DaemonId) -> bool {
    is_attaching(daemon) && !poison::lock(&ATTACHES, "attaches").failed_once.contains(daemon)
}

/// Every daemon this window is following, in the order the window shows them.
///
/// For naming the machines there are when somebody has named one there is not. The window's
/// order rather than the config file's, so the list reads the way `muster window` prints it.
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
    pub roster: Roster,
    /// What the numbered chords name at this moment, so the answer carries the same numbers
    /// the sidebar is drawing rather than leaving a reader to guess them.
    pub numbering: Numbering,
    /// Every pane, with the state the window would paint for it - which is not always the one
    /// the daemon reported: `done` is this window's answer rather than the daemon's, because a
    /// daemon cannot see which window has been looked at.
    pub agents: Vec<PaneAgent>,
    /// Each followed daemon: how much of its truth Muster has, and enough about it to decide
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

/// One pane's agent, as this window paints it.
#[derive(Debug, Clone, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts about an agent, one each")]
pub(crate) struct PaneAgent {
    pub episodes: Box<muster_core::mirror::backend::PaneEpisodes>,
    pub pane: PaneKey,
    pub has_agent: bool,
    pub state: AgentState,
    /// The daemon's published state for `since_ms`, with link loss applied.
    pub watch_state: AgentState,
    pub state_source: &'static str,
    pub program_status: muster_core::mirror::ProgramStatuses,
    pub decorations: Vec<muster_core::mirror::backend::PaneDecoration>,
    /// What it read before its daemon stopped answering, while `state` is `Unreachable`.
    pub last_state: Option<AgentState>,
    /// When the agent last changed state, in milliseconds since the epoch: as its daemon saw
    /// it, or as this window did when the daemon cannot say. Zero for a pane nothing has
    /// stamped, which a window only holds between a daemon describing a pane and that change
    /// reaching `report`.
    pub since_ms: i64,
    /// Whether the state is the agent's own report.
    pub reported: bool,
    /// Whether the daemon's rules have stopped reading this agent's screen.
    pub unreadable: bool,
    pub prompt_covered_by: Option<String>,
    /// Why a wake for its agent is held at its prompt, in words, while one is.
    pub wake_held: Option<String>,
    pub facts: AgentFacts,
    /// What a program in the pane says of its progress.
    pub progress: Option<Progress>,
    /// A bell in the pane has gone unseen.
    pub rang: bool,
    pub adapter: muster_core::mirror::Adapter,
    /// What the pane's program has left unread, while it has stopped reading. Boxed because it
    /// is rare, and this travels by value to every watch.
    pub unread_input: Option<Box<muster_core::mirror::UnreadInput>>,
    /// The session the pane's agent reported, boxed for the same reason: most panes have none.
    pub session: Option<Box<AgentSession>>,
    /// What its daemon holds to type at the agent's next idle, empty prompt.
    pub compaction: muster_core::mirror::PendingCompaction,
    /// The compaction thresholds applying to the pane, boxed as the session is.
    pub thresholds: Option<Box<muster_core::compaction::Applied>>,
    /// Whether its agent can be cleared, by the manifests its daemon holds.
    pub clearable: bool,
    /// Whether it can be marked unread: an agent this window paints idle, which has finished
    /// and been seen, as its daemon holds it.
    pub markable_unread: bool,
    /// When the agent entered shown state idle (after waiting and done overlays), in ms since
    /// Unix epoch by its daemon's clock. None when not shown idle or unknown.
    pub idle_since_ms: Option<u64>,
    /// When the pane last accepted input, in ms since Unix epoch by its daemon's clock.
    pub last_input_at_ms: Option<u64>,
    pub context_generation: u64,
}

/// The session a pane's agent runs, as it reported it, and how its daemon resumes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentSession {
    pub id: String,
    pub resume: Option<muster_core::mirror::Resume>,
}

/// How much of one daemon's truth the window has, as the shell and a watch are told it.
#[derive(Debug, Clone)]
pub(crate) struct DaemonHealth {
    pub daemon: DaemonId,
    pub health: Health,
    /// Why, when it is not connected.
    pub detail: String,
}

/// One machine this window is attached to, as anything outside the core reads it.
///
/// Muster is the only thing that can answer this. A socket can be asked what it holds and the
/// OS can be asked which process holds a socket, and nothing gets from one to the other - so
/// the pairing is Muster's to keep, because Muster either started the daemon or chose to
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
}

/// Every pane every followed daemon holds, as this window paints it.
///
/// The part of [`window`] a watch starts from, without building a view and a roster it would
/// throw away.
pub(crate) fn agents() -> Vec<PaneAgent> {
    poison::lock(&SESSION, "session").agents()
}

/// How much of each followed daemon's truth the window has, read off its mirror.
///
/// The mirror rather than the last health announced, because every change to a mirror's health
/// is announced after it is written - so a watch that reads this after registering hears any
/// change it missed here on its channel instead.
pub(crate) fn daemon_health() -> Vec<DaemonHealth> {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .iter()
        .map(|(daemon, backend)| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            DaemonHealth {
                daemon: daemon.clone(),
                health: mirror.health(),
                detail: mirror.health_detail().to_string(),
            }
        })
        .collect()
}

/// What a machine's line in `muster window` says beside its health: why it is not connected, or
/// for a connected one, what its last restart cost.
/// What to tell a person about a daemon that runs no plugins, since it then takes no compaction
/// thresholds from this config and nothing else would say why. `subject` names the daemon.
fn too_old_for_plugins(runs_plugins: Option<bool>, subject: &str) -> Option<String> {
    (runs_plugins == Some(false)).then(|| {
        format!(
            "{subject} is older than Lua plugins, so it is sent no plugins and none of their \
             settings, compaction's thresholds included; it goes on compacting by whatever \
             thresholds it already held. Update Muster on its machine and restart its daemon, \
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
        Some(more) => format!("{detail} {more}"),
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
    let (view, roster, others) = {
        let mirrors = session.mirrors();
        let view = session.view_with(window, &mirrors);
        let roster = session.roster_with(window, &view, &mirrors);
        (view, roster, session.other_windows(window, &mirrors))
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
    }
}

/// Why a pane could not be attached.
pub(crate) enum AttachError {
    Unreachable(String),
    NoSuchPane { pane: String, held: usize, dropped: usize },
    NoChannel(String),
}

/// Whether this machine has told this window what it holds.
///
/// The difference between "this machine is empty" and "this machine has not answered yet", and
/// the reason asking for a tab waits for it. A daemon Muster attached to already has a
/// session, and asking it for a tab in the moment before its first snapshot lands is a
/// window that opens onto a tab nobody asked for and leaves the one they did behind.
///
/// A daemon Muster just started answers this true and holds nothing, which is the case the ask
/// exists for - it simply happens on that bootstrap rather than a moment before it. A daemon
/// still restoring has not said all it holds, and answers false until it says it is done.
fn has_spoken(daemon: &DaemonId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.get(daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.health() == Health::Connected && !mirror.restoring()
    })
}

/// The first attached daemon on this machine, in the order the config named them, then any the
/// config does not name - the `local` Muster finds for itself.
pub(crate) fn first_local_daemon(window: WindowId) -> Option<DaemonId> {
    local_daemons_in_order(window)
        .into_iter()
        .find_map(|(daemon, attached)| attached.then_some(daemon))
}

/// The daemon on this machine a window with nothing to show asks for its first tab: the first the
/// config names, waited for while its first attempt to attach is under way, so which machine a
/// window starts on does not depend on which answered first. `None` while it waits; a daemon
/// whose attach has failed once is passed over, though it is still retried.
fn local_daemon_to_fill_from(window: WindowId) -> Option<DaemonId> {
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
/// the two a caller wants is a decision about whether Muster is acting on its own or on
/// somebody's keystroke, and that is not a decision to make by default.
pub(crate) fn first_attached_daemon(window: WindowId) -> Option<DaemonId> {
    let session = poison::lock(&SESSION, "session");
    session.windows[window].composition.daemons().next().map(|daemon| daemon.id.clone())
}

/// Shows a daemon-owned pane in this window, and points the keyboard at it.
///
/// The daemon is asked where the pane lives before anything is built, because the answer
/// decides whether there is anything to build. A region shows a tab and only the daemon
/// knows which tab a pane is in - and a window that attaches to a pane no daemon holds is
/// the failure that has cost this project the most time, because it looks exactly like a
/// window that renders and ignores the keyboard.
///
/// Which daemon holds the pane is searched for rather than said, because at this moment
/// nobody knows: `argv` carries a pane id and a config file carries daemons, and the two are
/// joined here. Every daemon already being followed is asked; a Muster with no config has one
/// to ask, this install's own daemon on this machine.
pub(crate) fn attach(window: WindowId, pane_id: &str) -> Result<Arc<AttachedPane>, AttachError> {
    let pane = PaneId::new(pane_id);
    follow_implicitly_if_nothing_else(Implicitly::Waiting).map_err(AttachError::Unreachable)?;
    // A window opened onto one pane is a window like any other: it holds tabs, and a tab nobody
    // holds joins it. Without this it never said it was open, so it held nothing but the tab on
    // screen, and every other tab the daemon had was listed by no window at all.
    say_this_window_is_open(window);

    // The pane may be on a daemon still attaching, and a window asked for one pane has nothing
    // else to show, so it waits for that daemon as long as a first snapshot is waited for.
    if locate(&pane).is_none() {
        wait_for_attaches(FIRST_SNAPSHOT);
    }
    let (daemon, tab) = locate(&pane).ok_or_else(|| AttachError::NoSuchPane {
        pane: pane_id.to_string(),
        held: panes_followed(),
        dropped: 0,
    })?;

    let attached = {
        let mut session = poison::lock(&SESSION, "session");

        // This pane's channel by hand, before the rest. The reconcile below opens one for
        // every other pane in the tab and logs whatever refuses; this one has a caller
        // waiting on an answer, so its refusal is returned rather than written down.
        session.open_channel(&daemon, &pane).map_err(AttachError::NoChannel)?;

        // One region per tab, not per pane. A tab's panes are the tab's own tree and they
        // are rendered inside one region; attaching a second pane from a tab already on
        // screen is asking for the keyboard, not for a second copy of the tab.
        let region = session.windows[window]
            .composition
            .surface(&daemon, &tab)
            .expect("the daemon holding this pane is one being followed");
        session.windows[window].composition.focus_pane(region, pane.clone());
        session.windows[window].presentation.folded_tabs.remove(&tab);
        session.reconcile(&daemon);

        session
            .channel(&daemon, &pane)
            .map(Arc::clone)
            .ok_or_else(|| AttachError::NoChannel("the channel opened and then went".to_string()))?
    };

    // What the tabs are is settled by the reconcile above; this is only about which of them
    // this window may show, and about a window somebody asked for that has none.
    {
        let mut session = poison::lock(&SESSION, "session");
        let opening = &mut session.windows[window];
        // A close asked for before this attach finished still stands: `closing` was a flag of
        // its own beside `opened` until the two became one lifecycle.
        if opening.lifecycle != Lifecycle::Closing {
            opening.lifecycle = Lifecycle::Open;
        }
        log::info(
            "window.opened",
            fields! {
                "window" => opening.name.to_string(),
                "arrangement" => arrangement_path(opening).unwrap_or_default(),
            },
        );
    }
    settle_what_the_window_shows(window);
    // Outside the lock, because emitting reaches the shell and a shell reacting to an event
    // by dispatching a request is ordinary.
    publish("attach");
    Ok(attached)
}

/// Whether this window is following a daemon, or has one on its way. A configured daemon still
/// attaching counts: it is the one the window was pointed at, and following another in its place
/// would show a session nobody asked for.
fn following_anything() -> bool {
    let followed = !poison::lock(&SESSION, "session").backends.is_empty();
    followed || attaching_anything()
}

fn panes_followed() -> usize {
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

/// Which followed daemon holds the tab Muster calls this, if any followed one does.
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
/// A name is Muster's own and unique across every attached machine, so exactly one daemon can
/// hold it. Two would mean one name was minted for two panes, which is a bug in the mint rather
/// than something a caller could have said more precisely - hence the warning rather than a
/// refusal, and the first answer rather than none.
fn locate(pane: &PaneId) -> Option<(DaemonId, TabId)> {
    poison::lock(&SESSION, "session").locate(pane)
}

/// Settles what this window is showing, after anything that could have changed it.
///
/// Two rules with an order between them. Take in whatever the machines have already said -
/// including any tab nobody holds that is this window's to take - and only then ask for a
/// tab, so the window that asks is one that genuinely has nothing to open onto.
fn settle_what_the_window_shows(window: WindowId) {
    reconcile_every_daemon();
    open_a_tab_if_the_window_is_empty(window);
}

/// [`settle_what_the_window_shows`] for every window that has opened, after a daemon said
/// something any of them may need to act on.
fn settle_what_every_window_shows() {
    reconcile_every_daemon();
    let opened = poison::lock(&SESSION, "session").windows.opened();
    for window in opened {
        open_a_tab_if_the_window_is_empty(window);
    }
}

/// Brings every attached machine's tabs into the window, whatever order the events arrived in.
///
/// A launch is two requests - follow the daemons, then open the window - with a renderer, a
/// menu and a window built in between, and a machine's first snapshot lands somewhere in that
/// gap. Reconciling here rather than waiting for the next thing a daemon says is what stops the
/// window deciding it is empty while holding a snapshot that says otherwise, which is a window
/// that asks for a tab nobody wanted and opens onto it.
///
/// Idempotent, and the same call the event path makes for one daemon.
fn reconcile_every_daemon() {
    {
        let mut session = poison::lock(&SESSION, "session");
        let daemons: Vec<DaemonId> = session.backends.keys().cloned().collect();
        for daemon in &daemons {
            session.reconcile(daemon);
        }
    }
    move_departed_parts();
}

/// Writes the arrangement down, if it has changed since the last time.
///
/// Called from `publish`, which is every moment composition is settled - and most of those
/// change nothing about it, because a publish also follows every agent transition. So the
/// comparison is against the text last written rather than against the record: the same
/// arrangement renders to the same bytes, and identical bytes are a write that does not
/// happen.
///
/// Replaced rather than appended to, through a temporary beside it: a window that quit while
/// this was half-written would otherwise come back to a file that parses as far as the third
/// region and stops.
fn save(session: &mut Session, window: WindowId) {
    if !session.windows[window].is_open() || session.windows[window].arrangement.is_none() {
        return;
    }
    // A tab its daemons keep as one tree has its widths in that tree (MIP-8, section 9).
    let kept: BTreeSet<TabId> = {
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        session.windows[window]
            .composition
            .tabs()
            .filter(|tab| spanning::tree_kept(tab, mirror))
            .map(|tab| tab.id.clone())
            .collect()
    };
    let window = &mut session.windows[window];
    let Some((path, written)) = window.arrangement.as_mut() else { return };
    let mut arrangement =
        Saved::of(&window.composition, window.presentation.clone(), &session.font_sizes)
            .forgetting_weights(|tab| kept.contains(tab));
    if let Some(left) = &window.left {
        arrangement = arrangement.keeping(left, &window.awaiting);
    }
    arrangement.removed = window.removed.iter().cloned().collect();
    arrangement.departed_parts = window.departed_parts.iter().cloned().collect();
    for daemon in window.departed.values() {
        if arrangement.daemons.iter().all(|kept| kept.id != daemon.id) {
            arrangement.daemons.push(daemon.clone());
        }
    }
    let text = saved::to_toml(&arrangement);
    if &text == written {
        return;
    }

    let file = PathBuf::from(&*path);
    let staged = file.with_extension("writing");
    let result = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(&staged, &text))
        .and_then(|()| std::fs::rename(&staged, &file));

    match result {
        Ok(()) => *written = text,
        Err(error) => {
            log::warn(
                "composition.save.failed",
                fields! {
                    "path" => path.clone(),
                    "detail" => error.to_string(),
                    "impact" => "this window opens as a first launch does next time - the \
                                 daemons and their panes are unaffected, only the arrangement",
                    "check" => "whether that directory exists and is writable",
                },
            );
            // Cleared so a directory that becomes writable again is picked up by the next
            // publish rather than after the arrangement happens to change twice.
            written.clear();
        }
    }
}

/// The arrangement this window was left in, or nothing.
///
/// A file that will not read is a log line and nothing more. Every way this fails ends with a
/// window that opens the way a first launch does, which is a worse morning and not a broken
/// one - and refusing to open at all over a state file would be the wrong trade by a mile.
fn saved_arrangement(window: WindowId) -> Option<Saved> {
    let path = arrangement_path(&poison::lock(&SESSION, "session").windows[window])?;
    saved_arrangement_at(&path)
}

/// Where a window's arrangement is written, if it remembers one.
fn arrangement_path(window: &Window) -> Option<String> {
    window.arrangement.as_ref().map(|(path, _)| path.clone())
}

/// The arrangement at `path`, or nothing, on the terms [`saved_arrangement`] gives.
fn saved_arrangement_at(path: &str) -> Option<Saved> {
    let text = std::fs::read_to_string(path).ok()?;
    match saved::from_toml(&text) {
        Ok(saved) => Some(saved),
        Err(detail) => {
            log::warn(
                "composition.restore.failed",
                fields! {
                    "path" => path,
                    "detail" => detail,
                    "impact" => "this window opens as a first launch does; nothing about the \
                                 daemons or their panes is affected",
                    "check" => "the file itself - it is TOML, and it is replaced by the next \
                                arrangement this window settles on",
                },
            );
            None
        }
    }
}

/// Another window's arrangement, for laying out its tabs in an answer about it.
///
/// Read on every `muster window` and every redraw of a layout watch, so a file that will not read
/// is said once per file rather than each time, and in the words of a read: no window opens from
/// it here.
fn another_windows_arrangement(path: &str) -> Option<Saved> {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let text = std::fs::read_to_string(path).ok()?;
    match saved::from_toml(&text) {
        Ok(saved) => Some(saved),
        Err(detail) => {
            if poison::lock(&SAID, "unreadable-arrangements").insert(path.to_string()) {
                log::warn(
                    "composition.read.failed",
                    fields! {
                        "path" => path,
                        "detail" => detail,
                        "impact" => "this window's tabs are described without their layout; \
                                     when it opens, it opens as a first launch does",
                        "check" => "the file itself - it is TOML, and it is replaced by the next \
                                    arrangement that window settles on",
                    },
                );
            }
            None
        }
    }
}

/// The window's own chrome as the file left it, or what a first launch gets.
///
/// Read from disk rather than from the session, because the one caller outside the restore asks
/// during launch: a shell has to know where to put the window before it shows it, and `open()`
/// has not run yet. One function so the two answers cannot differ.
pub(crate) fn saved_presentation(window: WindowId) -> Presentation {
    saved_arrangement(window).map(|saved| saved.presentation).unwrap_or_default()
}

/// Says where the window has settled, so the next launch can put it back.
///
/// One way only. Nothing here announces a `PresentationChanged` in reply, because the shell is
/// the only thing that can move a window and telling it a frame would mean answering a drag
/// that is still happening with where it started.
///
/// Saved rather than published, which is where this differs from every other change here. A
/// frame moves nothing the window is showing, and a drag produces a hundred of these a second -
/// so republishing a view and a roster for each would be per-event work in the one path that
/// cannot afford it. The file is the only thing that has to hear about it.
///
/// A report that arrives before the window has opened is remembered and not written, which is
/// the ordinary case at launch: the shell has a frame the moment the window exists, and the
/// arrangement it would be saved over has not been read yet. `open` writes it a moment later.
pub(crate) fn set_window_frame(window: WindowId, frame: Option<Frame>, full_screen: bool) {
    let mut session = poison::lock(&SESSION, "session");
    session.windows[window].presentation =
        session.windows[window].presentation.clone().with_frame(frame, full_screen);
    save(&mut session, window);
}

fn settle_folds(session: &mut Session) {
    let holding = &session.holding;
    for window in session.windows.values_mut() {
        if window.is_open() {
            let tabs: BTreeSet<_> = window.composition.tabs().map(|tab| tab.id.clone()).collect();
            let pending: BTreeSet<_> = window
                .left
                .iter()
                .flat_map(|left| &left.tabs)
                .filter(|tab| {
                    holding.holds(&window.name, &tab.id)
                        && tab.regions.iter().any(|region| window.awaiting.contains(&region.daemon))
                })
                .map(|tab| tab.id.clone())
                .collect();
            window
                .presentation
                .folded_tabs
                .retain(|tab| tabs.contains(tab) || pending.contains(tab));
        }
    }
    for window in session.windows.opened() {
        if let Some(pane) = session.keyboard_key(window) {
            let held = &mut session.windows[window];
            if held.last_keyboard.as_ref().is_some_and(|last| last != &pane)
                && let Some(tab) = held.composition.showing()
            {
                held.presentation.folded_tabs.remove(tab);
            }
            held.last_keyboard = Some(pane);
        }
    }
}

/// Tells the shell what each window is showing.
///
/// The whole view rather than what moved. A shell handed the whole answer holds no picture
/// of its own to patch, and the message is a few hundred bytes for a window nobody can fill
/// past about fifteen panes.
/// `cause` names what asked, for the log line that says a window moved.
///
/// Every window at once, because what changed may be in any of them: a daemon's events say
/// nothing about which window shows the pane they are about. Windows divide the tabs between
/// them, so building every window's roster walks the same panes one window holding every tab
/// would; what each further window adds is its arrangement compared and its two messages
/// compared against the last ones it was sent.
fn publish(cause: &str) {
    let publishing = poison::lock(&PUBLISHING, "publishing");
    // What the front window is showing is also the answer to which agents have been seen, so
    // the two are settled together rather than left to drift. `noticed` is the panes that were
    // waiting to be noticed and have now been - re-announced below, after the shell has been
    // handed the arrangement they appear in.
    let (published, noticed, focus, conversation_placements) = {
        let mut guard = poison::lock(&SESSION, "session");
        let session = &mut *guard;
        // Before the view is built, and over every daemon rather than whichever one prompted
        // this. Several paths change what is on screen without going near a reconcile:
        // showing a tab that was just created, surfacing a pane from the sidebar, giving a
        // daemon its first region, reopening a saved arrangement. Making this a precondition
        // of building the view means none of them can get it wrong, rather than each having
        // to remember - and both halves have already been got wrong that way.
        //
        // A region that has not been reconciled has no pane, so nothing in it has the
        // keyboard and every keybinding meaning "the focused pane" is refused. A pane with no
        // channel is one a shell must not spawn a bridge for, so it renders blank until
        // something republishes.
        let daemons: Vec<DaemonId> = session.backends.keys().cloned().collect();
        for daemon in &daemons {
            session.reconcile(daemon);
        }
        settle_folds(session);
        session.rebase_bridge_counts();
        // Only the windows that have opened: one not yet open has no shell window to draw in,
        // and a view sent there would be lost while `sent` recorded it as delivered.
        let (built, conversation_placements) = {
            let mirrors = session.mirrors();
            session
                .windows
                .ids()
                .into_iter()
                .filter(|window| session.windows[*window].is_open())
                .map(|window| {
                    let view = session.view_with(window, &mirrors);
                    let roster = session.roster_with(window, &view, &mirrors);
                    let numbering = session.numbering(window, &roster);
                    let placed = conversation::placed_in(
                        &roster,
                        &mirrors,
                        &session.windows[window].conversations,
                    );
                    ((window, view, roster, numbering), (window, placed))
                })
                .unzip::<_, _, Vec<_>, Vec<_>>()
        };
        // Seen means on screen in the window in front, and only one window is in front. Fed
        // once, from that window: fed by each in turn, whichever published last would decide
        // what had been seen.
        let front = session.front;
        let in_front = built
            .iter()
            .find(|(window, ..)| *window == front)
            .map(|(_, view, ..)| view.showing().clone())
            .unwrap_or_default();
        let noticed = session.attention.showing(in_front);
        session.report_seen(&noticed.reported);
        // Here rather than in `focus`, because a split, a new tab, a tab step and a closed pane
        // all move the keyboard without going through it - and every one of them ends here.
        for (window, ..) in &built {
            if let Some(pane) = session.keyboard_key(*window) {
                session.windows[*window].focus_history.visited(pane);
            }
        }
        let keyboard = session.keyboard_key(front);
        let told = session.pane_focus.keyboard(keyboard);
        let focus = session.focus_reports(told);
        // The typeable watch is settled against what any window shows, and for a reason of its
        // own: what it says is that a pane renders and swallows what is typed into it, and a pane
        // no region is drawing renders nothing - so a socket bound for one is owed no bridge until
        // a window shows it. A window behind another is still drawing its panes.
        let shown: BTreeSet<PaneKey> =
            built.iter().flat_map(|(_, view, ..)| view.showing().iter().cloned()).collect();
        watchdog::showing(shown);
        // Here because this is the moment composition is settled, and because everything that
        // changes it ends up here - so nothing has to remember to save.
        for (window, ..) in &built {
            save(session, *window);
        }
        session.forget_what_closed();
        let colors = machine_colors();
        let published: Vec<Published> = built
            .into_iter()
            .map(|(window, view, roster, numbering)| {
                let sent = &mut session.windows[window].sent;
                let view_message = convert::view(&view);
                let roster_message = convert::roster(&roster, &numbering, &colors);
                let view_message = sent.view(&view_message).then_some(view_message);
                let roster_message = sent.roster(&roster_message).then_some(roster_message);
                Published {
                    name: session.windows[window].name.clone(),
                    view,
                    roster,
                    numbering,
                    view_message,
                    roster_message,
                }
            })
            .collect();
        (published, noticed, focus, conversation_placements)
    };

    if published
        .iter()
        .all(|window| window.view_message.is_none() && window.roster_message.is_none())
    {
        log::debug("publish.unchanged", fields! { "cause" => cause });
    }
    for window in published {
        window.emit(cause);
    }
    // A follow thread can publish immediately after sync. The shell needs the new leaves first.
    let conversations =
        conversation::sync(&mut poison::lock(&SESSION, "session"), conversation_placements);
    drop(publishing);
    conversations.publish();
    // Every change to an arrangement ends in a publish, including one to a tab no window shows,
    // so a watcher drawing the layout hears of each. Many publishes change nothing it draws;
    // telling it which would mean reading every daemon's sizes here.
    watch::publish(&Seen::Layout);

    tell_focus(focus);
    // After the view, so that a pane surfaced by this very publish has somewhere to be
    // painted before it is told it is no longer waiting on anyone.
    for pane in &noticed.settled {
        announce_state(pane);
    }
    // A pane this publish put on screen is a pane somebody can now see, so whatever it was
    // asking for it is asking no longer.
    for pane in &noticed.withdrawn {
        announce_attention(pane, Attend::Withdrawn);
    }
    read_what_is_looked_at();
    announce_asking();
    banners::announce();
    move_departed_parts();
}

/// One window's part of a publish, settled under the lock and sent after it.
struct Published {
    name: WindowName,
    view: View,
    roster: Roster,
    numbering: Numbering,
    /// None when the shell already has it.
    view_message: Option<ViewChanged>,
    roster_message: Option<RosterChanged>,
}

impl Published {
    /// Tells the shell, and the log, whatever of this window it has not been told yet.
    fn emit(self, cause: &str) {
        let Published { name, view, roster, numbering, view_message, roster_message } = self;
        // The shape, not the fact. "the view changed" is useless in a bug report and what it
        // changed to is the whole answer - a window rendering the wrong thing and a window
        // rendering nothing are one line apart here (`architecture.md`, the diagnostic log).
        if let Some(message) = view_message {
            let key = |key: &PaneKey| format!("{}@{}", key.pane, key.daemon);
            log::info(
                "view.published",
                fields! {
                    "cause" => cause,
                    "window" => name.to_string(),
                    "tab" => view.tab.as_ref().map(ToString::to_string).unwrap_or_default(),
                    "keyboard" => view.keyboard.as_ref().map(key).unwrap_or_default(),
                    "zoomed" => view.zoomed.as_ref().map(key).unwrap_or_default(),
                    "tree" => match &view.tree {
                        Some(tree) => tree.to_string(),
                        None => "(not yet published)".to_string(),
                    },
                    "machines" => view
                        .machines
                        .iter()
                        .map(|machine| machine.daemon.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                },
            );
            ffi::emit(&Event::new(event::Payload::ViewChanged(message)).for_window(name.as_str()));
        }
        if let Some(message) = roster_message {
            log::info(
                "roster.published",
                fields! {
                    "cause" => cause,
                    "window" => name.to_string(),
                    "tabs" => roster.tabs().count().to_string(),
                    "tabs_on_screen" => roster.tabs().filter(|tab| tab.on_screen).count().to_string(),
                    "panes" => roster.panes().count().to_string(),
                    "on_screen" => roster.panes().filter(|pane| pane.on_screen).count().to_string(),
                    "numbering" => describe_numbering(&numbering),
                },
            );
            ffi::emit(
                &Event::new(event::Payload::RosterChanged(message)).for_window(name.as_str()),
            );
        }
    }
}

/// Applies what a daemon just said to what Muster is holding open.
///
/// Separate from reporting it, and finished before reporting starts: reporting reaches the
/// shell, the shell reacts by dispatching, and a dispatch that arrived while this held the
/// session would deadlock against it on the same thread.
fn reconcile(daemon: &DaemonId) {
    let opened = {
        let mut session = poison::lock(&SESSION, "session");
        session.reconcile(daemon);
        session.windows.values().any(Window::is_open)
    };
    move_departed_parts();
    // A standing rule rather than a launch-time one, because the states that produce a
    // daemon with nothing on screen keep arriving: a tab Muster asked for a moment ago
    // and is waiting on, a daemon that came back after a restart with its tabs, a tab closed
    // from another client while its daemon still holds others.
    //
    // Standing from the moment the window knows what it is showing, and not before. Following
    // the daemons and opening the window are two requests with a renderer, a menu and a window
    // built between them, and the first bootstrap arrives in that gap - so without the guard
    // this answers a question `open` is still on its way to answering, and the saved
    // arrangement then lands on top of the answer as a second region onto the same tab.
    // `open` calls this itself, as its own second step, once the restore has had its say.
    //
    // Safe only while nothing closes a region deliberately - the day a user can put one away,
    // this would reopen it on the next thing the daemon said, and the rule needs to learn the
    // difference between empty and dismissed.
    if opened {
        settle_what_every_window_shows();
    }
}

/// Moves each part a reconcile found taken out of its tab into a tab of its own. After every
/// place that reconciles under the session's lock, since the moves are requests that need it.
fn move_departed_parts() {
    let departing = std::mem::take(&mut poison::lock(&SESSION, "session").departing);
    for departure in departing {
        departure.move_into_a_tab_of_its_own();
    }
}

/// A machine's part of a tab that was taken out of the tab while the machine was unreachable,
/// and goes into a tab of its own on that machine now that it answers.
#[derive(Debug)]
struct Departure {
    window: WindowId,
    daemon: DaemonId,
    tab: TabId,
    label: Option<String>,
    /// The panes to move, arranged as the part's copy has them.
    own: Option<LayoutNode>,
    floating: Vec<muster_core::floating::FloatingPane<Option<String>>>,
    /// Whether the part's other panes go back into the tab once these have left it: only some of
    /// its panes were removed.
    rest_rejoins: bool,
}

impl Departure {
    /// Moves the part's panes into a new tab, its first pane making the tab and each split of
    /// its own tree made again by moving the first pane of its second side beside the first pane
    /// of its first, at the copy's ratio. One request per pane, so a refusal part way leaves
    /// some panes in each tab, every one still running; it is logged, and nothing is retried.
    fn move_into_a_tab_of_its_own(self) {
        use muster_core::mirror::backend::{CopyLayout, CopyNode};

        let into = mint_tab();
        let mut asked = Vec::new();
        let mut layout = CopyLayout::default();
        if let Some(root) = &self.own {
            let panes = root.panes();
            asked.push(BackendIntent::MovePane {
                pane: panes[0].clone(),
                to: MoveDestination::NewTab {
                    tab: into.clone(),
                    name: self.label.clone(),
                    hidden: false,
                },
            });
            rebuilt(root, &into, &mut Vec::new(), &mut asked);
            layout.root = Some(CopyNode::of(root));
        }
        for (index, float) in self.floating.iter().enumerate() {
            layout.floating.push(float.clone());
            let based_on = u64::try_from(index).expect("number of floats fits in u64");
            let at = InTree {
                tab: into.clone(),
                layout: layout.clone(),
                generation: based_on + 1,
                based_on,
                based_on_local_float_revision: 0,
                hidden: false,
                color: None,
            };
            asked.push(BackendIntent::MovePane {
                pane: float.pane.clone(),
                to: MoveDestination::InTree(at),
            });
        }
        // Stops at the first refusal; the panes moved by then stay in the new tab.
        let mut moved_all = true;
        for intent in &asked {
            if let Err(refusal) = submit(self.window, &self.daemon, intent, Keyboard::StaysPut) {
                self.unmoved(&into, &refusal);
                moved_all = false;
                break;
            }
        }
        let mut session = poison::lock(&SESSION, "session");
        let window = &mut session.windows[self.window];
        if moved_all {
            window.departed_parts.remove(&(self.tab.clone(), self.daemon.clone()));
        }
        // Forgotten even when a move was refused, so the panes rejoin the tab rather than the next
        // reconcile asking again, which would ask again for as long as the refusal lasts.
        for pane in self
            .own
            .iter()
            .flat_map(LayoutNode::panes)
            .chain(self.floating.iter().map(|float| &float.pane))
        {
            window.removed.remove(&(self.tab.clone(), pane.clone()));
        }
        if self.rest_rejoins {
            window.composition.let_in(&self.daemon, &self.tab);
            drop(session);
            reconcile(&self.daemon);
        }
    }

    fn unmoved(&self, into: &TabId, refusal: &Refusal) {
        log::warn(
            "tab.part.departed.unmoved",
            fields! {
                "daemon" => self.daemon.to_string(),
                "tab" => self.tab.to_string(),
                "into" => into.to_string(),
                "detail" => refusal.to_string(),
                "impact" => "some panes taken out of the tab while their machine was \
                             unreachable did not reach a tab of their own: they are left out of \
                             every tab this window shows, or back in the tab they were taken out \
                             of; every pane is still running",
                "check" => "`muster window` for where the machine's panes are, and `muster pane \
                            move --tab` to put them where they belong",
            },
        );
    }
}

/// `node` with only the panes in `keep`, each split left with one side giving way to it.
fn only(node: &LayoutNode, keep: &BTreeSet<PaneId>) -> Option<LayoutNode> {
    match node {
        LayoutNode::Pane(pane) => keep.contains(pane).then(|| node.clone()),
        LayoutNode::Split { axis, ratio, first, second } => {
            match (only(first, keep), only(second, keep)) {
                (Some(first), Some(second)) => Some(LayoutNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (one, None) | (None, one) => one,
            }
        }
    }
}

/// The moves and divider settings that make `node`, whose first pane is in `tab` already, again
/// in `tab`: each split's second side's first pane moved beside its first side's first pane,
/// then each side made in its half.
fn rebuilt(node: &LayoutNode, tab: &TabId, path: &mut Vec<Branch>, asked: &mut Vec<BackendIntent>) {
    let LayoutNode::Split { axis, ratio, first, second } = node else { return };
    let (Some(near), Some(moved)) =
        (first.panes().first().copied(), second.panes().first().copied())
    else {
        return;
    };
    let side = match axis {
        SplitAxis::Columns => Side::Right,
        SplitAxis::Rows => Side::Down,
    };
    asked.push(BackendIntent::MovePane {
        pane: moved.clone(),
        to: MoveDestination::Beside { tab: tab.clone(), pane: near.clone(), side },
    });
    asked.push(BackendIntent::SetSplitRatio {
        tab: tab.clone(),
        path: path.clone(),
        ratio: *ratio,
    });
    path.push(Branch::First);
    rebuilt(first, tab, path, asked);
    path.pop();
    path.push(Branch::Second);
    rebuilt(second, tab, path, asked);
    path.pop();
}

/// Turns what one daemon said into a log line and, where the window renders it, an event.
///
/// The whole of D's answer to "agent states are the point": every pane's transitions reach
/// the log, and the attached one's reaches the chrome. Which pane the window is showing is
/// the shell's business, so every pane is sent and the shell decides.
fn announce(daemon: &DaemonId, notice: Notice) {
    match notice {
        Notice::RunCoreAction(asked) => {
            // Off the daemon's reader thread, which the action's own requests to this daemon
            // are answered on.
            let running = daemon.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("muster-core-action-{daemon}"))
                .spawn(move || crate::handler::run_for_program(&running, asked));
            if let Err(error) = spawned {
                log::warn(
                    "core_action.unstarted",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "error" => error.to_string(),
                        "impact" => "a program's core action was not run, and the program is \
                                     told it may have run once the daemon's wait runs out",
                        "check" => "how many threads this process has; the system refused one",
                    },
                );
            }
            return;
        }
        Notice::ProcessesReplaced { .. } => cancel_all_images(daemon),
        Notice::Bootstrapped { changes, unreadable } => {
            announce_bootstrap(daemon, changes, unreadable);
            release_closed_forwards(daemon, None);
        }
        Notice::Changed(change) => {
            if let Some(event) = canvas_change(daemon, &change) {
                if change.republishes() {
                    publish(change.kind());
                }
                ffi::emit(&event);
                return;
            }
            if let Change::PaneRemoved { pane, .. } = &change {
                note_closed_in(daemon, pane);
            }
            // Two questions, not one. Composition is reconciled when something it names may
            // have moved; the view and the roster are republished whenever they would read
            // differently - and a pane's name is in the roster without being anywhere
            // composition can see.
            if change.moves_structure() {
                reconcile(daemon);
                catch_up_tab_trees(daemon);
            }
            if change.republishes() {
                publish(change.kind());
            }
            // A pane moved into a tab another machine holds makes a nameless part of it here,
            // which takes the tab's name now rather than at this machine's next reconnect.
            if matches!(change, Change::TabAdded(_)) {
                catch_up_tab_names(daemon);
            }
            if let Change::TabAdded(tab) | Change::TabRecolored(tab) = &change {
                catch_up_tab_color(tab);
            }
            if let Change::PaneRemoved { pane, called, closing } = &change {
                tell_closed_maker(daemon, pane, called.as_deref(), *closing);
                release_closed_forwards(daemon, Some(pane));
            }
            if matches!(change, Change::PaneAdded(_) | Change::PaneRemoved { .. }) {
                share_callsigns();
            }
            // A helper reopened after its maker ended is told so, as one found at a bootstrap is.
            if matches!(change, Change::PaneAdded(_)) {
                tell_closed_makers();
            }
            report(daemon, &change);
        }
        Notice::Stale { detail } => {
            // Deliberately not a detach. A stale daemon is one Muster expects back, and its
            // regions are the last true thing anyone knows about it - closing them would
            // empty the window every time a laptop's lid shut (`architecture.md`,
            // degradation).
            log::warn(
                "backend.stale",
                fields! {
                    "daemon" => daemon.to_string(),
                    "detail" => detail.clone(),
                    "impact" => "panes keep rendering and the agent states shown are now a \
                                 guess about the present",
                    "check" => "whether the daemon is still running, and for a remote one \
                                whether the tunnel is up",
                },
            );
            // What the mirror says rather than `stale` outright, so the shell and `muster window`
            // read one word: a daemon this window never held a session with is `disconnected`.
            let said = {
                let session = poison::lock(&SESSION, "session");
                session.backends.get(daemon).map(|backend| {
                    let mirror = poison::lock(&backend.mirror, "mirror");
                    (mirror.health(), mirror.health_detail().to_string())
                })
            };
            let (now, detail) = said.unwrap_or((Health::Stale, detail));
            health(daemon, now, &detail);
        }
        Notice::Reconnected => {
            log::info("backend.reconnected", fields! { "daemon" => daemon.to_string() });
            health(daemon, Health::Connected, "");
            report_again(daemon);
            ask_for_bridges_again(daemon);
        }
    }
    announce_asking();
}

fn announce_bootstrap(daemon: &DaemonId, changes: Vec<Change>, unreadable: usize) {
    log::info(
        "mirror.bootstrap",
        fields! {
            "daemon" => daemon.to_string(),
            "changes" => changes.len().to_string(),
            "unreadable" => unreadable.to_string(),
        },
    );
    if unreadable > 0 {
        log::warn(
            "mirror.tabs_unreadable",
            fields! {
                "daemon" => daemon.to_string(),
                "count" => unreadable.to_string(),
                "impact" => "these tabs are not drawn, and neither are their panes",
                "check" => "a daemon of this protocol never sends a tree that does not \
                            read, so this is a bug on one side or the other - the \
                            daemon's log for the snapshot, and the protocol versions \
                            the two sides were built with",
            },
        );
    }
    // A bootstrap replaces the whole picture, so anything composition names may have
    // gone in the gap it was rebuilt across.
    reconcile(daemon);
    publish("bootstrap");
    health(daemon, Health::Connected, "");
    partners::dirty();
    catch_up_tab_names(daemon);
    catch_up_tab_colors(daemon);
    catch_up_tab_trees(daemon);
    for change in &changes {
        if let Change::PaneRemoved { pane, called, closing } = change {
            tell_closed_maker(daemon, pane, called.as_deref(), *closing);
        }
    }
    tell_closed_makers();
    share_callsigns();
    for change in changes {
        if let Some(event) = canvas_change(daemon, &change) {
            ffi::emit(&event);
        } else {
            report(daemon, &change);
        }
    }
}

/// Asks for a bridge for every pane of this daemon that nothing has dialed, now that it answers.
///
/// The moment a bridge can attach again. The bridges started while the daemon was away failed
/// to, and their failures are not new endings - the pane was already dark - so nothing else
/// asks until the watch on panes nothing has dialed, three deadlines after the drop. On a devenv
/// tunnel that came back in a second, that was fourteen seconds of dead panes on a working
/// connection, and a notification to check the machine was reachable four seconds after it was
/// (kan a_2YQD5xCFq). Every such pane also starts its wait over, so what it says if it stays
/// dark is about the bridge rather than about a connection that is back.
fn ask_for_bridges_again(daemon: &DaemonId) {
    let unstarted = watchdog::reconnected(daemon);
    let asked: Vec<PaneKey> = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            return;
        }
        let now = clock::monotonic_now();
        let shown: Vec<PaneKey> = unstarted
            .into_iter()
            .filter(|pane| session.holds(pane) && session.in_a_held_tab(pane))
            .collect();
        shown.into_iter().filter(|pane| session.respawns.reconnected(pane, now).is_some()).collect()
    };
    if asked.is_empty() {
        return;
    }
    for pane in &asked {
        watchdog::ask(pane, Ask::Unprompted);
    }
    log::info(
        "bridge.reconnect.asked",
        fields! {
            "daemon" => daemon.to_string(),
            "panes" => asked.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
        },
    );
    publish("backend_reconnected");
}

/// Tells panes they gained or lost the keyboard of a focused window./// Tells panes they gained or lost the keyboard of a focused window. The daemon writes the
/// report only to a program that asked (`muster_core::pane_focus`).
fn tell_focus(focus: Vec<(Arc<AttachedPane>, bool)>) {
    for (pane, focused) in focus {
        pane.input.focus(focused);
    }
}

/// A daemon came back, so the finishes this window reported seen to it may never have arrived.
/// Attention takes them back and reports again whatever is on screen now; the rest are `done`
/// again until somebody looks (`Attention::reconnected`). A focus report sent while it was away
/// was dropped too, so each of its panes is told again whether it has focus
/// (`PaneFocus::reconnected`).
fn report_again(daemon: &DaemonId) {
    let (noticed, focus) = {
        let mut session = poison::lock(&SESSION, "session");
        let noticed = session.attention.reconnected(daemon);
        session.report_seen(&noticed.reported);
        let panes: Vec<PaneKey> = session.panes.get(daemon).map_or_else(Vec::new, |held| {
            held.keys().map(|pane| PaneKey::new(daemon, pane)).collect()
        });
        let told = session.pane_focus.reconnected(panes);
        (noticed, session.focus_reports(told))
    };
    tell_focus(focus);
    for pane in &noticed.settled {
        announce_state(pane);
    }
}

fn canvas_change(daemon: &DaemonId, change: &Change) -> Option<Event> {
    let Change::CanvasChanged { pane, revision, reset } = change else { return None };
    Some(Event::new(event::Payload::CanvasChanged(crate::proto::CanvasChanged {
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
        revision: *revision,
        reset: *reset,
    })))
}

fn report(daemon: &DaemonId, change: &Change) {
    if let Change::FinishedUnseen { pane, unseen } = change {
        log::info(
            "agent.finished_unseen",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "unseen" => *unseen,
            },
        );
    }
    if let Change::AgentStateChanged { pane, from, to } = change {
        log::info(
            "agent.state",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "from" => from.as_str(),
                "to" => to.as_str(),
            },
        );
    }

    if let Change::Restored(restored) = change {
        restored_from_disk(daemon, restored);
    }
    if let Change::Restarted(restart) = change {
        restarted(daemon, restart);
    }
    if let Change::RestartSettled = change {
        clear_problem(
            &format!("restarted:{daemon}"),
            "every agent the restart stopped is back or its pane closed, and the machine holds \
             panes again",
        );
    }
    if let Change::ClipboardWrite { pane, text } = change {
        let allowed = clipboard_writes_allowed();
        log::info(
            "clipboard.write",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "characters" => text.chars().count().to_string(),
                "allowed" => allowed.to_string(),
            },
        );
        if allowed {
            ffi::emit(&Event::new(event::Payload::ClipboardWrite(ClipboardWrite {
                daemon_id: daemon.to_string(),
                pane_id: pane.to_string(),
                text: text.clone(),
            })));
        }
    }
    if let Change::PasteHeld { pane, text } = change {
        log::info(
            "paste.held",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "characters" => text.chars().count().to_string(),
            },
        );
        ffi::emit(&Event::new(event::Payload::PasteHeld(PasteHeld {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            text: text.clone(),
        })));
    }

    // What the painting watch words a silent pane's warning by. Recorded and nothing more, as
    // every call into the watch is (`watchdog`, its lock rule).
    if let Change::AgentDescribed(pane) | Change::PaneAdded(pane) = change {
        let key = PaneKey::new(daemon, pane);
        let reader = poison::lock(&SESSION, "session").not_reading(&key);
        watchdog::stopped_reading(&key, reader);
    }

    // Recorded before anything is announced, because it is what the announcement depends on.
    // The lock is let go before anything is emitted, on the same terms as `announce_state`
    // below: emitting reaches the shell, the shell reacts by dispatching, and a dispatch
    // arriving while this held the session would deadlock against it on the same thread.
    let attended = attended(daemon, change);
    if let Some((pane, attend)) = attended {
        announce_attention(&pane, attend);
    }
    requiet_if_an_agent_came_or_went(change);
    if let Change::HumanNoticed(group) = change {
        human_noticed(daemon, group);
        announce_groups();
    }
    announce_daemon_metadata(daemon, change);

    if let Some(pane) = change.announces_agent_state() {
        announce_state(&PaneKey::new(daemon, pane));
    }
    // A bell never asks for anybody. It marks the pane, and only the first one nobody has
    // heard changes the mark, so only that one is announced: a shell holding Tab rings for
    // every keystroke.
    if let Change::Rang(pane) = change {
        let key = PaneKey::new(daemon, pane);
        let marked = poison::lock(&SESSION, "session").attention.bell(&key);
        if marked {
            announce_state(&key);
        }
    }
    if let Change::PaneRemoved { pane, .. } = change {
        cancel_image(daemon, pane);
        watch::publish(&Seen::Closed(PaneKey::new(daemon, pane)));
    }
}

fn announce_daemon_metadata(daemon: &DaemonId, change: &Change) {
    match change {
        Change::MessagingChanged => {
            partners::changed_on(daemon);
            conversation::messaging_changed();
        }
        Change::HumanNoticed(group) => {
            partners::noticed(&GroupKey { daemon: daemon.clone(), group: group.clone() });
        }
        Change::PaneAdded(_) | Change::PaneRemoved { .. } => partners::dirty(),
        Change::PluginActionsChanged => {
            ffi::emit(&Event::new(event::Payload::PluginActionsChanged(
                crate::proto::PluginActionsChanged {},
            )));
        }
        _ => {}
    }
}

pub(crate) fn partner_refresh_progress(daemon: &str) -> (u64, u64) {
    partners::progress(daemon)
}

pub(crate) fn partner_notice_progress(daemon: &str, group: &str) -> u64 {
    partners::notice_progress(daemon, group)
}

/// Somebody marked the pane unread (`Attention::marked_unread`). Before its daemon is told, so
/// that the finish it sends back is nothing new and raises no banner.
pub(crate) fn mark_unread(pane: &PaneKey) {
    let changed = poison::lock(&SESSION, "session").attention.marked_unread(pane);
    if changed {
        announce_state(pane);
    }
    announce_asking();
}

/// The pane's daemon refused to mark it unread, so it reads as its daemon has it again.
pub(crate) fn mark_unread_refused(pane: &PaneKey) {
    let changed = poison::lock(&SESSION, "session").attention.unmarked(pane);
    if changed {
        announce_state(pane);
    }
    announce_asking();
}

/// A daemon refused this window's report that it saw these panes, so they are `done` here again,
/// as they still are on the daemon (`Attention::refused`).
fn seen_refused(panes: &[PaneKey]) {
    let settled = poison::lock(&SESSION, "session").attention.refused(panes);
    log::warn(
        "attention.seen.refused",
        fields! {
            "panes" => panes.iter().map(ToString::to_string).collect::<Vec<String>>().join(","),
            "impact" => "these panes read done again in this window, as they do on their daemon \
                         and in every other window, until somebody looks at them again",
            "check" => "a daemon refuses changes while it hands its panes to another; its log \
                        says whether that handoff failed, and why",
        },
    );
    for pane in &settled {
        announce_state(pane);
    }
    announce_asking();
}

/// What a daemon's change does to attention: whether a finish landed on a pane somebody was
/// looking at, which is the difference between `idle` and `done`, and what the pane is now
/// asking of anybody.
///
/// `state_since` is kept beside attention and nowhere else, because these arms are the daemon's
/// own word. A look settling `done` to `idle` goes through attention alone, so it does not
/// restart how long the agent has been resting.
fn attended(daemon: &DaemonId, change: &Change) -> Option<(PaneKey, Attend)> {
    match change {
        Change::AgentStateChanged { pane, from, to } => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            if from != to {
                session.state_since.insert(key.clone(), clock::wall_clock_millis());
            }
            session.observe(&key).map(|attend| (key, attend))
        }
        Change::FinishedUnseen { pane, .. } => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            session.observe(&key).map(|attend| (key, attend))
        }
        // A pane this window is meeting for the first time. Muster saw no transition for it,
        // so nothing is asked of anybody: a banner would be Muster announcing history at launch.
        Change::PaneAdded(pane) => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            if session.agent_state(&key).is_some() {
                session.state_since.entry(key.clone()).or_insert_with(clock::wall_clock_millis);
            }
            let finished = session.finished_unseen(&key);
            let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
            // Before it is met, so that a quiet pane met blocked does not ask.
            let quiet = session.quiet(&key);
            session.attention.quiet(&key, quiet, state, finished);
            if session.attention.met(&key, state, finished) {
                session.report_seen(std::slice::from_ref(&key));
            }
            None
        }
        // Whether a pane is quiet travels with what names it, so this is where it changes.
        Change::PaneRelabelled(pane) => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            let (quiet, finished) = (session.quiet(&key), session.finished_unseen(&key));
            let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
            session.attention.quiet(&key, quiet, state, finished).map(|attend| (key, attend))
        }
        Change::PaneRemoved { pane, .. } => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            session.state_since.remove(&key);
            session.pane_focus.forget(&key);
            for window in session.windows.values_mut() {
                window.focus_history.forget(&key);
            }
            let attended = session.attention.forget(&key);
            attended.map(|attend| (key, attend))
        }
        Change::Notified { pane, title, body } => {
            let key = PaneKey::new(daemon, pane);
            let note = Note { title: title.clone(), body: body.clone() };
            let mut session = poison::lock(&SESSION, "session");
            let agent = session.recognized_agent(&key);
            if let Some(agent) = &agent {
                log::debug(
                    "attention.notification.agent",
                    fields! { "pane" => key.to_string(), "agent" => agent.as_str(), "title" => title.as_str() },
                );
            }
            let attended = session.attention.notified(
                &key,
                note,
                agent.as_deref(),
                clock::wall_clock_millis(),
            );
            attended.map(|attend| (key, attend))
        }
        _ => None,
    }
}

/// What a daemon said when it finished putting back what it held before it last stopped.
///
/// Nothing asks a restoring daemon for a first tab, because its tabs are on their way; so this
/// is where that ask happens, if the window is still empty now that they have arrived. It is
/// also when a daemon that answered after the window opened gets its saved places back, since
/// only now has it described every tab it holds.
fn restored_from_disk(daemon: &DaemonId, restored: &Restored) {
    log::info(
        "daemon.restored",
        fields! {
            "daemon" => daemon.to_string(),
            "lost_tabs" => restored.lost_tabs.len().to_string(),
            "lost_panes" => restored.lost_panes.len().to_string(),
        },
    );
    restore_late(daemon);
    if restored.saving_stopped {
        log::warn(
            "daemon.saving_stopped",
            fields! {
                "daemon" => daemon.to_string(),
                "impact" => "the daemon has stopped writing down its tabs and panes, so if it \
                             stops, what changed from now on does not come back",
                "check" => "the daemon's own log, which says why it could not save - most \
                            often a full or read-only disk",
            },
        );
    }
    if poison::lock(&SESSION, "session").windows.values().any(Window::is_open) {
        settle_what_every_window_shows();
    }
}

/// Says that a daemon answering is a new run, and what that cost the panes it held.
///
/// A warning rather than an error: nothing is broken now, and the roster is not forced open over
/// somebody's work. It stands while the restart needs somebody, and a `RestartSettled` takes it
/// down.
fn restarted(daemon: &DaemonId, restart: &Restart) {
    log::warn(
        "daemon.restarted",
        fields! {
            "daemon" => daemon.to_string(),
            "started_again" => restart.started_again.to_string(),
            "lost" => restart.lost.len().to_string(),
            "resumed" => restart.resumed.iter().map(|(pane, _, agent)| format!("{pane}:{agent}")).collect::<Vec<_>>().join(" "),
            "stopped" => restart.stopped.iter().map(|(pane, _, agent)| format!("{pane}:{agent}")).collect::<Vec<_>>().join(" "),
            "impact" => "every process in its panes is new: shells start again in their \
                         directories, and an agent runs again only where the daemon resumed it",
            "check" => "why the daemon stopped, in its own log beside its socket; a crash \
                        there is a bug",
        },
    );
    raise_problem(
        &format!("restarted:{daemon}"),
        Severity::Warning,
        &restart.describe(daemon.as_str()),
    );
}

/// Renames this machine's part of each grouped tab whose name is behind another part's.
///
/// A tab spanning machines holds its name on each of them, ordered by a generation, and a
/// machine that was away when the tab was renamed comes back with the old name (MIP-3, section
/// 2). The part with the highest generation holds the name; a lagging part is told it, at that
/// generation, when its machine answers again, and a part a move just made is told it at once.
fn catch_up_tab_names(daemon: &DaemonId) {
    let lagging: Vec<(TabId, Option<String>, u64)> = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else { return };
        let here: Vec<(TabId, u64)> = poison::lock(&backend.mirror, "mirror")
            .tabs()
            .map(|tab| (tab.id.clone(), tab.generation))
            .collect();
        here.into_iter()
            .filter_map(|(tab, generation)| {
                let (newest, label) = session
                    .backends
                    .iter()
                    .filter(|(other, _)| *other != daemon)
                    .filter_map(|(_, other)| {
                        let mirror = poison::lock(&other.mirror, "mirror");
                        mirror.tab(&tab).map(|part| (part.generation, part.label.clone()))
                    })
                    .max_by_key(|(generation, _)| *generation)?;
                (newest > generation).then_some((tab, label, newest))
            })
            .collect()
    };
    // A rename names its tab and moves no keyboard, so any window can send it.
    let window = poison::lock(&SESSION, "session").front;
    for (tab, name, generation) in lagging {
        let intent = BackendIntent::RenameTab { tab: tab.clone(), name, generation };
        if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
            log::warn(
                "tab.name.catch_up_failed",
                fields! {
                    "daemon" => daemon.to_string(),
                    "tab" => tab.to_string(),
                    "detail" => refusal.to_string(),
                    "impact" => "this machine's part of the tab keeps an older name; the \
                                 window shows the newest one, and another window reading only \
                                 this machine shows the old one",
                    "check" => "`muster tab rename` sets the name on every part again",
                },
            );
        }
    }
}

fn tab_color_parts(
    session: &Session,
    tab: &TabId,
) -> Vec<(DaemonId, muster_core::color::TabColor)> {
    session
        .backends
        .iter()
        .filter_map(|(daemon, backend)| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.tab(tab).map(|part| (daemon.clone(), part.color.clone()))
        })
        .collect()
}

fn catch_up_tab_colors(daemon: &DaemonId) {
    let tabs: Vec<_> = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else { return };
        poison::lock(&backend.mirror, "mirror").tabs().map(|tab| tab.id.clone()).collect()
    };
    for tab in tabs {
        catch_up_tab_color(&tab);
    }
}

fn catch_up_tab_color(tab: &TabId) {
    let (parts, window) = {
        let session = poison::lock(&SESSION, "session");
        (tab_color_parts(&session, tab), session.front)
    };
    let Some(newest) = parts.iter().map(|(_, color)| color).max() else { return };
    let intent = BackendIntent::SetTabColor { tab: tab.clone(), color: newest.clone() };
    for (daemon, color) in &parts {
        if color < newest
            && let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut)
        {
            log::warn(
                "tab.color.catch_up_failed",
                fields! {
                    "daemon" => daemon.to_string(),
                    "tab" => tab.to_string(),
                    "detail" => refusal.to_string(),
                },
            );
        }
    }
}

fn submit_on(channel: &dyn BackendChannel, intent: &BackendIntent) -> Result<Outcome, Refusal> {
    let outcome = channel.submit(intent);
    let (refused, unanswered) = refused_or_unanswered(&outcome);
    log::info(
        "intent.submitted",
        fields! {
            "intent" => intent.redacted(),
            "backend" => channel.description(),
            "created" => outcome.as_ref().ok().and_then(|outcome| outcome.created.clone())
                .map(|pane| pane.to_string()).unwrap_or_default(),
            "refused" => refused,
            "unanswered" => unanswered,
        },
    );
    outcome
}

/// Writes each tab spanning machines back to every part of it whose copy the merge of all of
/// them has moved past, for the tabs `daemon` holds a part of (MIP-8, `muster_core::spanning`).
///
/// Worked out under the lock and sent outside it, keeping the channel read with the tree so
/// a reused daemon name cannot send it to a later session. A write a daemon refuses is one it
/// had moved on from - a pane of its own opened or closed after the mirrors were read - and
/// the change that moved it arrives as an event that runs this again, so nothing is retried here.
fn catch_up_tab_trees(daemon: &DaemonId) {
    let writes = {
        let mut session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let writable = |machine: &DaemonId| session.holds_spanning_trees(machine);
        let mut writes = Vec::new();
        let mut departed_parts = Vec::new();
        for (window, held) in session.windows.iter() {
            let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
            for tab in held
                .composition
                .tabs()
                .filter(|tab| tab.daemons().any(|part| part == daemon))
                .filter(|tab| spanning::spans(tab, mirror))
            {
                let (parts, mut settled) = spanning::parts_of(
                    tab,
                    mirror,
                    writable,
                    |machine| session.supports_floats(machine),
                    |_| false,
                );
                held.count_departed(&mut settled, &session.backends);
                let Some(merged) = spanning::merge(&parts, &settled) else { continue };
                if !held.departed.is_empty() {
                    for machine in parts.iter().flat_map(|part| spanning::machines_in(&part.copy)) {
                        if held.departed.contains_key(&machine)
                            && !session.backends.contains_key(&machine)
                        {
                            departed_parts.push((window, tab.id.clone(), machine));
                        }
                    }
                }
                writes.extend(
                    merged
                        .writes
                        .into_iter()
                        .filter(|write| {
                            write.layout.floating.is_empty()
                                || session.supports_floats(&write.daemon)
                        })
                        .map(|write| TabTreeCatchUp::new(&session, tab.id.clone(), write)),
                );
            }
        }
        drop(mirrors);
        for (window, tab, machine) in departed_parts {
            session.windows[window].departed_parts.insert((tab, machine));
        }
        writes
    };
    for write in writes {
        write.submit();
    }
}

struct TabTreeCatchUp {
    channel: Arc<dyn BackendChannel>,
    tab: TabId,
    write: spanning::Write,
}

impl TabTreeCatchUp {
    fn new(session: &Session, tab: TabId, write: spanning::Write) -> Self {
        let channel = Arc::clone(&session.backends[&write.daemon].channel);
        Self { channel, tab, write }
    }

    fn submit(self) {
        let Self { channel, tab, write } = self;
        let machine = write.daemon.clone();
        let intent = BackendIntent::SetTabTree {
            tab: tab.clone(),
            layout: write.layout,
            zoomed: write.zoomed,
            generation: write.generation,
            based_on: write.based_on,
            based_on_local_float_revision: write.based_on_local_float_revision,
        };
        if let Err(refusal) = submit_on(channel.as_ref(), &intent) {
            log::warn(
                "tab.layout.write_refused",
                fields! {
                    "daemon" => machine.to_string(),
                    "tab" => tab.to_string(),
                    "generation" => write.generation.to_string(),
                    "detail" => refusal.to_string(),
                    "impact" => "this machine's copy of the tab's tree stays behind the window's \
                                 for now; the window still draws the merged tree, and a window \
                                 that can reach only this machine draws its older copy",
                    "check" => "a refusal naming an older tree or a pane opened or closed is \
                                ordinary and is followed by a write that is taken; one that \
                                repeats for the same tab is a bug in the merge or the daemon's \
                                checks, and the daemon's log holds its side",
                },
            );
        }
    }
}

/// Takes `pane` out of the tab of this window's that keeps a place for it, without closing it: a
/// pane on a machine that is not answering, which only that machine could close (MIP-8,
/// section 7). Every part that answers is written without it, and its machine keeps the pane.
pub(crate) fn remove_from_tab(window: WindowId, pane: &PaneId) -> Result<(), String> {
    let tab = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        session.windows[window]
            .composition
            .tabs()
            .find(|tab| {
                tab.daemons().any(|daemon| {
                    mirrors
                        .get(daemon)
                        .and_then(|held| held.tab(&tab.id))
                        .is_some_and(|layout| layout.copy.keeps_foreign(pane))
                })
            })
            .map(|tab| tab.id.clone())
    };
    let Some(tab) = tab else {
        return Err(format!(
            "no tab this window holds keeps a place for {pane} on another machine, so nothing \
             was removed. Either a window has already removed it, or its machine answered and \
             it is a pane to close rather than remove - `muster window --layout` shows the tab."
        ));
    };
    match rearrange(window, &tab, &spanning::Change::Remove { pane: pane.clone() }) {
        Some(Ok(_)) => {
            poison::lock(&SESSION, "session").windows[window].removed.insert((tab, pane.clone()));
            publish("intent");
            Ok(())
        }
        Some(Err(refusal)) => Err(refusal.to_string()),
        None => Err(format!(
            "{tab} is arranged by its machines one at a time, so {pane} has no place in it to \
             remove"
        )),
    }
}

/// A change to the arrangement of a tab written as one tree, worked out on that tree and written
/// to every part of it; `None` for any other request, which goes to its daemon as asked.
///
/// Here, on the one path every request takes, so a chord, a menu and the CLI all reach it: a part
/// holding another machine's panes refuses a resize, zoom or swap asked of it alone (MIP-8,
/// section 3). A divider is named in the tree a window draws, so it is found before it gets here
/// (`set_split_ratio`).
fn rearranged_as_tree(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
) -> Option<Result<Outcome, Refusal>> {
    let tab_of = |pane: &PaneId| {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon)?;
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).map(|held| held.tab.clone())
    };
    let (tab, change) = match intent {
        BackendIntent::ResizePane { pane, direction, fraction } => (
            tab_of(pane)?,
            spanning::Change::Resize { pane: pane.clone(), side: *direction, fraction: *fraction },
        ),
        BackendIntent::ZoomPane { pane } => {
            (tab_of(pane)?, spanning::Change::Zoom { pane: pane.clone() })
        }
        BackendIntent::SwapPanes { pane, with } => {
            (tab_of(pane)?, spanning::Change::Swap { pane: pane.clone(), with: with.clone() })
        }
        // A move inside the tab, so that the daemon's copy never changes shape at the generation
        // the other parts hold, where the merge's tie between them could undo it.
        BackendIntent::MovePane { pane, to: MoveDestination::Beside { tab, pane: onto, side } }
            if tab_of(pane).as_ref() == Some(tab) =>
        {
            let at = spanning::Spot::Beside { pane: onto.clone(), side: *side, ratio: None };
            (
                tab.clone(),
                spanning::Change::Place { pane: pane.clone(), daemon: daemon.clone(), at },
            )
        }
        _ => return None,
    };
    rearrange(window, &tab, &change)
}

/// `change` made to `tab`'s whole tree and written to every part that can take it, when the tab
/// is written as one tree (`spanning::written`); `None` when it is not, and each machine
/// arranges its own part as asked.
///
/// Done once some part has taken the write: a part that refused it had moved on, and the
/// accepted write's own `TabChanged` runs the merge that catches it up.
pub(crate) fn floating_tab(
    window: WindowId,
    tab: &TabId,
    carrier: &DaemonId,
) -> Result<bool, Refusal> {
    let session = poison::lock(&SESSION, "session");
    let Some(tab) = session.windows[window].composition.tab(tab) else {
        return Err(Refusal::NotThere(format!("the window holds no tab {}", tab.as_str())));
    };
    let mirrors = session.mirrors();
    let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
    let parts = tab.daemons().cloned().collect::<BTreeSet<_>>();
    let participants = parts.iter().cloned().chain(std::iter::once(carrier.clone())).chain(
        parts
            .iter()
            .filter_map(|daemon| mirror(daemon)?.tab(&tab.id))
            .flat_map(|layout| spanning::foreign_panes(&layout.copy))
            .map(|(pane, alias)| {
                mirrors
                    .iter()
                    .find(|(_, mirror)| mirror.pane(pane).is_some_and(|pane| pane.tab == tab.id))
                    .map_or(alias, |(machine, _)| (*machine).clone())
            }),
    );
    if let Some(machine) =
        participants.into_iter().find(|machine| !session.supports_floats(machine))
    {
        return Err(Refusal::Declined(format!(
            "cannot confirm that {machine} supports floating panes; connect to a current daemon first"
        )));
    }
    Ok(!parts.contains(carrier) || spanning::spans(tab, mirror))
}

pub(crate) fn set_floating(
    window: WindowId,
    key: &PaneKey,
    expected_tab: Option<&TabId>,
    change: muster_core::floating::Change,
) -> Result<(), Refusal> {
    use muster_core::floating::{Change, StackPosition};
    let Some(tab) = tab_of(&key.daemon, &key.pane) else {
        return Err(Refusal::NotThere(format!("no pane {} on {}", key.pane, key.daemon)));
    };
    if expected_tab.is_some_and(|expected| expected != &tab) {
        return Err(Refusal::Declined("the pane has moved to another tab".into()));
    }
    if tab_is_hidden(&tab) {
        return Err(Refusal::Declined(
            "show the hidden pane before changing its floating placement".into(),
        ));
    }
    let keyboard_follows =
        matches!(change, Change::Minimized(true) | Change::StackPosition(StackPosition::Back))
            && poison::lock(&SESSION, "session").keyboard_key(window).as_ref() == Some(key);
    if floating_tab(window, &tab, &key.daemon)? {
        if let Some(result) =
            rearrange(window, &tab, &spanning::Change::Floating { pane: key.pane.clone(), change })
        {
            result?;
        } else {
            return Err(Refusal::Declined(
                "the tab changed while its floating placement was being arranged".into(),
            ));
        }
    } else {
        let intent = BackendIntent::SetFloating { pane: key.pane.clone(), tab, change };
        submit(window, &key.daemon, &intent, Keyboard::StaysPut)?;
    }
    if keyboard_follows {
        let mut session = poison::lock(&SESSION, "session");
        if session.keyboard_key(window).as_ref().is_some_and(|current| current != key) {
            return Ok(());
        }
        let view = session.view(window);
        let next = match change {
            Change::Minimized(true) => session.windows[window]
                .focus_history
                .clone()
                .back(|pane| view.showing().contains(pane))
                .or_else(|| view.step(Step::Next)),
            Change::StackPosition(StackPosition::Back) => view
                .floating
                .iter()
                .rev()
                .find(|float| !float.minimized && float.pane.is_some() && &float.key != key)
                .map(|float| float.key.clone()),
            _ => None,
        };
        if let Some(next) = next {
            session.point_keyboard_at(window, &next.daemon, &next.pane)?;
            drop(session);
            publish("focus");
        }
    }
    Ok(())
}

fn rearrange(
    window: WindowId,
    tab: &TabId,
    change: &spanning::Change,
) -> Option<Result<Outcome, Refusal>> {
    let (writes, read) = match worked_out(window, tab, change)? {
        Ok(worked_out) => worked_out,
        Err(refusal) => return Some(Err(refusal)),
    };
    // Every part refused, which is what a part says when a newer write landed after its copy was
    // read: another window's, or this one's own catch-up as it attached. Merged again from the
    // copies as they are now and asked once more, so a person pressing a key in that moment gets
    // the change rather than a refusal they can do nothing with. Only when nothing was taken: a
    // part that took the change holds it, and the merge carries it to the rest, where doing it
    // again would step a resize twice or zoom back out.
    let refusal = match write_trees(window, tab, writes) {
        Err(refusal) if !matches!(refusal, Refusal::Unanswered { .. }) => refusal,
        answered => return Some(answered),
    };
    let Ok((writes, now)) = worked_out(window, tab, change)? else {
        return Some(Err(refusal));
    };
    if now == read {
        return Some(Err(refusal));
    }
    log::info(
        "tab.layout.rearrange_retried",
        fields! { "tab" => tab.to_string(), "refused" => refusal.to_string() },
    );
    Some(write_trees(window, tab, writes))
}

/// What a part of a tab had said when a change was worked out: its generation and the panes it
/// holds, which are what a part checks a write against.
type Read = Vec<(DaemonId, u64, u64, BTreeSet<PaneId>)>;

/// `change` worked out on `tab`'s whole tree as the mirrors hold it now, with what each part had
/// said; `None` when the tab is not written as one tree ([`rearrange`]).
fn worked_out(
    window: WindowId,
    tab: &TabId,
    change: &spanning::Change,
) -> Option<Result<(Vec<spanning::Write>, Read), Refusal>> {
    let mut session = poison::lock(&SESSION, "session");
    let stale = session.stale_reads > 0;
    if stale {
        session.stale_reads -= 1;
    }
    let mirrors = session.mirrors();
    let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
    let held = session.windows[window].composition.tab(tab)?;
    if !spanning::written(held, mirror, |machine| session.holds_spanning_trees(machine)) {
        return None;
    }
    let attaching = session.attaching();
    let (mut parts, mut settled) = spanning::parts_of(
        held,
        mirror,
        |machine| session.holds_spanning_trees(machine),
        |machine| session.supports_floats(machine),
        |machine| attaching.contains(machine),
    );
    session.windows[window].count_departed(&mut settled, &session.backends);
    if stale {
        for part in &mut parts {
            part.generation = part.generation.saturating_sub(1);
        }
    }
    let read = parts
        .iter()
        .map(|part| {
            (part.daemon.clone(), part.generation, part.local_float_revision, part.holds.clone())
        })
        .collect();
    Some(match spanning::rearrange(&parts, &settled, change) {
        Ok(merged) => Ok((merged.writes, read)),
        Err(detail) => Err(Refusal::Declined(format!(
            "{detail}, so the tab {tab} was not rearranged. It spans machines, so its \
             arrangement is worked out on its whole tree; `muster window --json` says what that \
             tree holds now"
        ))),
    })
}

/// Writes each part's copy of a tab's tree, done once some part has taken it: a part that refused
/// had moved on, and the accepted write's own `TabChanged` runs the merge that catches it up.
fn write_trees(
    window: WindowId,
    tab: &TabId,
    writes: Vec<spanning::Write>,
) -> Result<Outcome, Refusal> {
    let mut refused = None;
    let mut taken = writes.is_empty();
    for write in writes {
        let intent = BackendIntent::SetTabTree {
            tab: tab.clone(),
            layout: write.layout,
            zoomed: write.zoomed,
            generation: write.generation,
            based_on: write.based_on,
            based_on_local_float_revision: write.based_on_local_float_revision,
        };
        let refused_by_test =
            poison::lock(&SESSION, "session").refusing_tree_writes.remove(&write.daemon);
        let answer = if refused_by_test {
            Err(Refusal::Declined(format!("a test refused this write to {}", write.daemon)))
        } else {
            submit(window, &write.daemon, &intent, Keyboard::StaysPut)
        };
        match answer {
            Ok(_) => taken = true,
            Err(refusal) => {
                log::warn(
                    "tab.layout.rearrange_refused",
                    fields! {
                        "daemon" => write.daemon.to_string(),
                        "tab" => tab.to_string(),
                        "generation" => write.generation.to_string(),
                        "detail" => refusal.to_string(),
                        "impact" => "this machine's copy of the tab keeps its arrangement from \
                                     before the change until the window catches it up",
                        "check" => "a refusal naming a newer tree or a pane opened or closed is \
                                    ordinary, and the next merge catches the copy up; one that \
                                    repeats for the same tab is a bug in the merge or the \
                                    daemon's checks, and the daemon's log holds its side",
                    },
                );
                record_tree_refusal(&mut refused, refusal);
            }
        }
    }
    match refused {
        Some(refusal) if !taken => Err(refusal),
        _ => Ok(Outcome::default()),
    }
}

/// Keeps the first refusal from writing a spanning tab's parts, except that an unanswered reply
/// always wins over a decline because that machine may have applied the change.
fn record_tree_refusal(refused: &mut Option<Refusal>, refusal: Refusal) {
    match (&refused, &refusal) {
        (Some(Refusal::Unanswered { .. }), _) => {}
        (_, Refusal::Unanswered { .. }) | (None, _) => *refused = Some(refusal),
        (Some(_), _) => {}
    }
}

/// How a pane arrives in a tab's tree: made there, or moved in from another tab.
pub(crate) enum Arriving<'a> {
    Made { new: NewPane, keyboard: Keyboard, split: Option<&'a Beside> },
    Moved { pane: PaneId },
}

/// Puts a pane `daemon` runs into `tab` at `spot`, worked out on the tab's whole tree: the pane's
/// own machine places it, made or moved in, with the tree as it leaves the tab, and then every
/// other part that can take it is written the same tree (MIP-8, section 6). Nothing is written
/// to the others when the pane's machine refuses, so no copy names a pane that was never placed.
///
/// For a place only a tree over every machine can say, such as below another machine's pane;
/// [`Session::tree_cannot_place`] says when the machines involved cannot keep one.
pub(crate) fn arrive(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    spot: spanning::Spot,
    arriving: &Arriving<'_>,
) -> Result<Outcome, Refusal> {
    let pane = match arriving {
        Arriving::Made { .. } => {
            poison::lock(&poison::lock(&SESSION, "session").minter, "minter").pane()
        }
        Arriving::Moved { pane } => pane.clone(),
    };
    let (at, writes, read) = arrival(window, daemon, tab, &pane, spot.clone())?;
    // The pane's own machine refused, which is what it says when a newer write landed after its
    // copy was read: another window's, or this one's own catch-up. Nothing was placed, so the
    // pane it was to be is placed once more, on the tree as the copies hold it now, as a
    // rearrangement is ([`rearrange`]). A pane id minted for it was never used, so it is kept.
    let (outcome, writes) = match place(window, daemon, &pane, at, arriving) {
        Ok(outcome) => (outcome, writes),
        Err(refusal) if matches!(refusal, Refusal::Unanswered { .. }) => return Err(refusal),
        Err(refusal) => {
            let Ok((at, writes, now)) = arrival(window, daemon, tab, &pane, spot) else {
                return Err(refusal);
            };
            if now == read {
                return Err(refusal);
            }
            log::info(
                "tab.layout.arrive_retried",
                fields! {
                    "tab" => tab.to_string(),
                    "pane" => pane.to_string(),
                    "refused" => refusal.to_string(),
                },
            );
            (place(window, daemon, &pane, at, arriving)?, writes)
        }
    };
    // The pane is placed whatever the other parts answer, so their answer is not this request's:
    // each refusal is logged as it comes, and the next merge catches that part up from the
    // pane's own machine, whose copy is now the newest. Answering with a refusal here would tell
    // a caller a pane it can see was never made, and asking again would make a second one.
    drop(write_trees(window, tab, writes));
    Ok(outcome)
}

/// Where `pane` goes in `tab` at `spot`, worked out on the tab's whole tree as the mirrors hold
/// it now: its own machine's place, the trees for every other part, and what each part had said.
fn arrival(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    pane: &PaneId,
    spot: spanning::Spot,
) -> Result<(InTree, Vec<spanning::Write>, Read), Refusal> {
    let (worked_out, read, hidden, color) = {
        let mut session = poison::lock(&SESSION, "session");
        let stale = session.stale_reads > 0;
        if stale {
            session.stale_reads -= 1;
        }
        let held = session.windows[window].composition.tab(tab).ok_or_else(|| {
            Refusal::NotThere(format!(
                "this window holds no tab called {tab}, so nothing was placed in it. Either it \
                 closed while this was in flight, or the name came from another window - \
                 `muster window` lists the tabs this one holds."
            ))
        })?;
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        let (mut parts, settled) = spanning::parts_of(
            held,
            mirror,
            |machine| session.holds_spanning_trees(machine),
            |machine| session.supports_floats(machine),
            |_| false,
        );
        if stale {
            for part in &mut parts {
                part.generation = part.generation.saturating_sub(1);
            }
        }
        let read: Read = parts
            .iter()
            .map(|part| {
                (
                    part.daemon.clone(),
                    part.generation,
                    part.local_float_revision,
                    part.holds.clone(),
                )
            })
            .collect();
        let change =
            spanning::Change::Place { pane: pane.clone(), daemon: daemon.clone(), at: spot };
        let hidden = mirrors.values().any(|held| held.tab(tab).is_some_and(|part| part.hidden));
        let color = mirrors
            .values()
            .filter_map(|held| held.tab(tab).map(|part| &part.color))
            .max()
            .filter(|color| color.generation != 0 || color.value.is_some())
            .cloned();
        (spanning::rearrange(&parts, &settled, &change), read, hidden, color)
    };
    let mut writes = worked_out
        .map_err(|detail| {
            Refusal::Declined(format!(
                "{detail}, so {pane} was not placed in the tab {tab}. Where a pane goes in a tab \
                 spanning machines is worked out on the tab's whole tree; `muster window --json` \
                 says what that tree holds now"
            ))
        })?
        .writes;
    // Missing when the tab's tree already names the pane: a part that has not yet said the pane
    // left it still lists it there, so the merge reads this as a move inside the tab and has
    // nothing for the pane's own machine to do.
    let Some(own) = writes.iter().position(|write| write.daemon == *daemon) else {
        return Err(Refusal::Declined(format!(
            "a part of the tab {tab} still names {pane} as one of its panes, though {daemon} \
             holds it elsewhere, so it was not placed: placing it needs {daemon} to move it, and \
             the tab's tree says it is already there. That part is caught up once it answers; \
             asking again then places it."
        )));
    };
    let own = writes.remove(own);
    let at = InTree {
        tab: tab.clone(),
        layout: own.layout,
        generation: own.generation,
        based_on: own.based_on,
        based_on_local_float_revision: own.based_on_local_float_revision,
        hidden,
        color,
    };
    Ok((at, writes, read))
}

/// Has `daemon` make or move in `pane` at `at`.
fn place(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    at: InTree,
    arriving: &Arriving<'_>,
) -> Result<Outcome, Refusal> {
    match arriving {
        Arriving::Made { new, keyboard, split } => {
            let intent = BackendIntent::CreatePane {
                placement: PanePlacement::InTree { pane: pane.clone(), at },
                new: new.clone(),
            };
            submit_from(window, daemon, &intent, *keyboard, *split)
        }
        Arriving::Moved { .. } => {
            let intent =
                BackendIntent::MovePane { pane: pane.clone(), to: MoveDestination::InTree(at) };
            submit(window, daemon, &intent, Keyboard::StaysPut)
        }
    }
}

/// Tells every other daemon holding helpers of `maker`, which `daemon` just closed, that it has
/// closed: a helper's daemon cannot see a maker on another machine close, and a window attached
/// to both can (MIP-7, section 6). `daemon` freed its own helpers as the maker closed.
fn tell_closed_maker(
    daemon: &DaemonId,
    maker: &PaneId,
    called: Option<&str>,
    closing: Option<muster_core::mirror::backend::Closing>,
) {
    let holding: Vec<DaemonId> = {
        let session = poison::lock(&SESSION, "session");
        session
            .backends
            .iter()
            .filter(|(other, _)| *other != daemon)
            .filter(|(_, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                mirror.panes().any(|pane| pane.maker.as_ref() == Some(maker) && !pane.maker_closed)
            })
            .map(|(other, _)| other.clone())
            .collect()
    };
    for other in holding {
        free_helpers(&other, maker, called, closing);
    }
}

/// Tells each daemon holding helpers whose maker no daemon holds that the maker has closed, as a
/// window that saw it would have: one closed while no window was open, or while this one could
/// not see its machine. Only once every daemon has answered, since until then the maker may be
/// on one that has not; and its name went with it, so the notice names it by its id.
fn tell_closed_makers() {
    let (orphaned, closed) = {
        let session = poison::lock(&SESSION, "session");
        let mut held = BTreeSet::new();
        let mut helpers = Vec::new();
        let mut closed = BTreeMap::new();
        let now_ms = now_ms();
        for (daemon, backend) in &session.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            if mirror.health() != Health::Connected {
                return;
            }
            for pane in mirror.panes() {
                held.insert(pane.id.clone());
                if let Some(maker) = pane.maker.as_ref().filter(|_| !pane.maker_closed) {
                    helpers.push((daemon.clone(), maker.clone()));
                }
            }
            for pane in mirror.closed(now_ms) {
                if let Some(closing) = pane.closing() {
                    let label = pane.label.clone().or_else(|| Some(pane.callsign.clone()));
                    closed.insert(pane.id.clone(), (label, closing));
                }
            }
        }
        let orphaned: BTreeSet<(DaemonId, PaneId)> =
            helpers.into_iter().filter(|(_, maker)| !held.contains(maker)).collect();
        (orphaned, closed)
    };
    for (daemon, maker) in orphaned {
        let known = closed.get(&maker);
        free_helpers(
            &daemon,
            &maker,
            known.and_then(|(label, _)| label.as_deref()),
            known.map(|(_, closing)| *closing),
        );
    }
}

fn free_helpers(
    daemon: &DaemonId,
    maker: &PaneId,
    called: Option<&str>,
    closing: Option<muster_core::mirror::backend::Closing>,
) {
    // It names helpers by their maker and moves no keyboard, so any window can send it.
    let window = poison::lock(&SESSION, "session").front;
    let intent = BackendIntent::MakerClosed {
        maker: maker.clone(),
        called: called.map(str::to_string),
        closing,
    };
    if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
        log::warn(
            "helper.maker_closed_untold",
            fields! {
                "daemon" => daemon.to_string(),
                "maker" => maker.to_string(),
                "detail" => refusal.to_string(),
                "impact" => "the maker's helpers on that machine stay quiet with nobody left to \
                             hear from them, and the person is not told they are still running",
                "check" => "whether that machine's daemon is older than protocol 1.6, which \
                            cannot be told; the next window to open tries again",
            },
        );
    }
}

/// Tells the shell which entries ask, and whether any do. Serialize settlement and delivery so
/// concurrent updates cannot leave the shell with an older list.
fn announce_asking() {
    static TELLING: Mutex<()> = Mutex::new(());
    let _telling = poison::lock(&TELLING, "asking");
    let (changed, lists) = {
        let mut session = poison::lock(&SESSION, "session");
        let asking = session.attention.anything_asking();
        let changed = (session.told_asking != Some(asking)).then_some(asking);
        session.told_asking = Some(asking);
        let entries = if asking { session.asking_entries(&session.agents()) } else { Vec::new() };
        let lists = session
            .windows
            .values_mut()
            .filter_map(|window| {
                if !window.is_open() || window.sent.asking.as_ref() == Some(&entries) {
                    return None;
                }
                window.sent.asking = Some(entries.clone());
                Some((window.name.clone(), entries.clone()))
            })
            .collect::<Vec<_>>();
        (changed, lists)
    };
    if let Some(asking) = changed {
        ffi::emit(&Event::new(event::Payload::AskingChanged(AskingChanged { asking })));
    }
    for (window, entries) in lists {
        ffi::emit(
            &Event::new(event::Payload::AskingListChanged(crate::proto::AskingListChanged {
                entries,
            }))
            .for_window(window.as_str()),
        );
    }
}

/// Tells the shell that a pane has started asking for somebody, or stopped.
///
/// The label travels with it rather than being looked up by the shell, because naming a pane
/// is the core's decision (`roster`) and a banner naming an agent differently from the row it
/// appears on is two names for one thing.
fn announce_attention(pane: &PaneKey, attend: Attend) {
    let (state, label, subtitle) = match attend {
        Attend::Raised(alert) => {
            let (label, subtitle) = describe_pane(pane).unwrap_or_default();
            (alert.as_str().to_string(), label, subtitle)
        }
        // Nothing to describe for a withdrawal, and often nothing left to describe it from -
        // the commonest one is a pane that closed.
        Attend::Withdrawn => (String::new(), String::new(), String::new()),
    };
    let note = poison::lock(&SESSION, "session").attention.note(pane).cloned();
    let (note_title, note_body) = note.map(|note| (note.title, note.body)).unwrap_or_default();
    log::info(
        "attention.changed",
        fields! {
            "daemon" => pane.daemon.to_string(),
            "pane" => pane.pane.to_string(),
            "state" => if state.is_empty() { "(withdrawn)".to_string() } else { state.clone() },
        },
    );
    ffi::emit(&Event::new(event::Payload::AttentionChanged(AttentionChanged {
        daemon_id: pane.daemon.to_string(),
        pane_id: pane.pane.to_string(),
        state,
        label,
        subtitle,
        note_title,
        note_body,
        ..AttentionChanged::default()
    })));
}

/// What waits for the human in a group moved: a message arrived for them, or they read it
/// (MIP-4, section 10). The human already reading the group's conversation is the human reading
/// it, so the daemon is told that instead of anybody being interrupted.
fn human_noticed(daemon: &DaemonId, group: &str) {
    let key = GroupKey { daemon: daemon.clone(), group: group.to_string() };
    let attend = {
        let mut session = poison::lock(&SESSION, "session");
        let notice = session.backends.get(daemon).and_then(|backend| {
            poison::lock(&backend.mirror, "mirror").human_notice(group).cloned()
        });
        let waiting = notice.as_ref().is_some_and(|notice| notice.count > 0);
        let looking = waiting && session.looking_at_conversation(&key);
        let previous = session.attention.human_notice(&key).map(|notice| notice.last);
        let latest = notice.as_ref().filter(|_| waiting && !looking).map(|notice| notice.last);
        if latest.is_none() {
            session.asking_previews.remove(&key);
        }
        if looking {
            session.read_as_human(&key);
        }
        let fetch = session.banners.noticed(&key, notice.as_ref(), looking);
        (
            session.attention.messaged(&key, notice, looking, clock::wall_clock_millis()),
            fetch,
            latest.filter(|seq| Some(*seq) != previous),
        )
    };
    let (attend, fetch, latest) = attend;
    if let Some(attend) = attend {
        announce_message(&key, attend);
    }
    if let Some(seq) = fetch {
        banners::fetch(&key, seq);
    }
    if let Some(seq) = latest.filter(|seq| Some(*seq) != fetch) {
        banners::fetch(&key, seq);
    }
    announce_asking();
    banners::announce();
}

/// Groups whose conversation the human has just come to look at, in a window that came to the
/// front or was focused, while a message there waits for them: the human reading them. Each is
/// read, and stops asking now rather than once the daemon has said so, as a pane somebody looks
/// at does.
fn read_what_is_looked_at() {
    let withdrawn: Vec<(GroupKey, Attend)> = {
        let mut session = poison::lock(&SESSION, "session");
        let asking: Vec<GroupKey> = session
            .attention
            .asking()
            .into_iter()
            .filter_map(|(asker, _)| match asker {
                Asker::Group(group) => Some(group),
                Asker::Pane(_) => None,
            })
            .collect();
        let mut withdrawn = Vec::new();
        for key in asking {
            if !session.looking_at_conversation(&key) {
                continue;
            }
            session.read_as_human(&key);
            session.banners.noticed(&key, None, true);
            if let Some(attend) =
                session.attention.messaged(&key, None, true, clock::wall_clock_millis())
            {
                withdrawn.push((key, attend));
            }
        }
        withdrawn
    };
    for (key, attend) in withdrawn {
        announce_message(&key, attend);
    }
}

/// Tells the shell a group started or stopped asking for the human, on the terms
/// [`announce_attention`] tells it of a pane.
fn announce_message(group: &GroupKey, attend: Attend) {
    let state = match attend {
        Attend::Raised(alert) => alert.as_str().to_string(),
        Attend::Withdrawn => String::new(),
    };
    let notice = poison::lock(&SESSION, "session").attention.human_notice(group).cloned();
    let notice = notice.unwrap_or_default();
    log::info(
        "attention.changed",
        fields! {
            "daemon" => group.daemon.to_string(),
            "group" => group.group.clone(),
            "state" => if state.is_empty() { "(withdrawn)".to_string() } else { state.clone() },
            "count" => notice.count,
        },
    );
    ffi::emit(&Event::new(event::Payload::AttentionChanged(AttentionChanged {
        daemon_id: group.daemon.to_string(),
        state,
        label: group.group.clone(),
        group: group.group.clone(),
        count: notice.count,
        from: notice.from,
        said: notice.said,
        ..AttentionChanged::default()
    })));
}

/// What to call one pane, and what its agent says it is doing.
///
/// One mirror rather than a whole roster. `Roster::of` locks every attached daemon and walks
/// every pane in the window, which is right for a list and far more than a single banner
/// needs - but it is the same two decisions, taken from the same two functions, so the name
/// on a notification and the name on its row cannot come apart.
pub(crate) fn describe_pane(pane: &PaneKey) -> Option<(String, String)> {
    let session = poison::lock(&SESSION, "session");
    let mirror = poison::lock(&session.backends.get(&pane.daemon)?.mirror, "mirror");
    let held = mirror.pane(&pane.pane)?;
    let label = muster_core::roster::pane_label(held);
    let subtitle = muster_core::roster::pane_subtitle(held, &label).unwrap_or_default();
    Some((label, subtitle))
}

/// Tells the shell what to paint for one pane's agent.
fn announce_state(pane: &PaneKey) {
    // Resolved before emitting, and with the lock let go in between. Emitting reaches the
    // shell, the shell reacts by dispatching, and a dispatch arriving while this held the
    // session would deadlock against it on the same thread.
    let Some(agent) = presented(pane) else { return };
    conversation::member_moved(pane);
    ffi::emit(&Event::new(event::Payload::PaneStateChanged(convert::pane_state(&agent))));
    watch::publish(&Seen::State(Box::new(agent)));
}

/// What the window should show for a pane, which is not always what the daemon said.
///
/// The mirror is read back rather than the change being taken at its word, because one of
/// the two changes that announce a pane carries no state at all - a pane that appears
/// already running is the case that needs this. For a transition the mirror was written
/// before this runs, so it holds exactly what the transition moved to.
///
/// Then `done` is laid over it: a finish the daemon holds that this window has not yet
/// reported seen (`attention`).
fn presented(pane: &PaneKey) -> Option<PaneAgent> {
    let session = poison::lock(&SESSION, "session");
    session.agent(pane)
}

/// Shows the roster or puts it away, and says what it settled on.
///
/// The write goes through `publish` like every other change, which is what gets it saved: the
/// arrangement is written down at the one moment composition is settled, and adding a second
/// place that remembers to save would be a second place that can forget.
pub(crate) fn toggle_sidebar(window: WindowId) {
    let (shown, name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let showing = &mut session.windows[window];
        showing.presentation.sidebar = !showing.presentation.sidebar;
        // Whatever Muster decided about the roster, the person just decided otherwise. Forgetting
        // that we opened it is what stops the last error clearing later and closing a roster
        // somebody deliberately reopened - or reopening one they deliberately put away.
        showing.opened_sidebar = false;
        (showing.presentation.sidebar, showing.name.clone(), showing.presentation.clone())
    };
    log::info("presentation.sidebar", fields! { "shown" => shown });
    announce_presentation(&name, &presentation);
    publish("sidebar");
}

/// Types text into a pane by name, whether or not a region is showing it.
///
/// By the daemon's answered send, the step a send with no window and the API's `pane.send` type
/// by: refused, saying why, when the daemon could not queue it, and unanswered when the answer
/// was lost. The round trip is made with the session let go, as a read's is. A daemon older than
/// that send, or a pane whose typing waits behind an image being pasted, gets it on the input
/// connection instead, which answers nothing, so there a send nothing could type is lost without
/// a word.
pub(crate) fn send_to_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    text: String,
    keys: Vec<String>,
    enter: bool,
) -> Result<(), Refusal> {
    let (channel, input, answers_sends) = {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "this window is not following a daemon called {daemon}, so nothing was sent."
            ))
        })?;
        if poison::lock(&backend.mirror, "mirror").pane(pane).is_none() {
            return Err(Refusal::NotThere(format!(
                "{daemon} holds no pane called {pane}, so nothing was sent. Most likely it \
                 closed while this was in flight."
            )));
        }
        let speaks =
            backend.follower.connection().control().map(|control| control.welcome().protocol);
        let older_than = |since: u32, what: &str| {
            speaks.as_ref().and_then(|protocol| {
                muster_daemon_proto::version::too_old(
                    &format!("the daemon {daemon}"),
                    protocol.as_ref(),
                    since,
                    what,
                    "sent",
                )
            })
        };
        // An older daemon would ignore the keys and press the Return alone, which can take a
        // dialog's other answer. A window hands an older daemon over to this build's when it can,
        // so this is a daemon that refused the handover.
        if let Some((what, since)) = muster_daemon_proto::version::send_needs(!keys.is_empty())
            && let Some(refused) = older_than(since, what)
        {
            return Err(Refusal::Declined(refused));
        }
        // Typing held behind an image being pasted is queued and sent once the image lands, so a
        // send then joins the queue, unanswered, rather than overtaking the image.
        let answers_sends = speaks.is_some()
            && older_than(muster_daemon_proto::version::SENDS_ANSWERED, "answer a send").is_none()
            && !backend.images.holds(pane);
        (Arc::clone(&backend.channel), Arc::clone(&backend.input), answers_sends)
    };
    if answers_sends {
        return channel.send(pane, text, keys, enter);
    }
    input.send(pane, InputEvent::Send { text, keys, enter }).map_err(|not_sent| {
        Refusal::Declined(format!(
            "nothing was sent to {pane}: {not_sent}. The window reconnects to a daemon on its \
             own; `muster window` says whether {daemon} is connected, and sending again once it \
             is sends it once."
        ))
    })
}

pub(crate) fn canvas_opened_by(from: &str, daemon: &str) -> Result<PaneKey, String> {
    let session = poison::lock(&SESSION, "session");
    let mut candidates = Vec::new();
    for (id, backend) in &session.backends {
        if !daemon.is_empty() && id.as_str() != daemon {
            continue;
        }
        let mirror = poison::lock(&backend.mirror, "mirror");
        candidates.extend(mirror.panes().filter_map(|pane| {
            let canvas = pane.kind.canvas()?;
            let name = pane.callsign.as_deref().unwrap_or(pane.id.as_str()).to_string();
            Some((
                PaneKey::new(id, &pane.id),
                name,
                canvas.opened_by.as_ref().map(ToString::to_string),
            ))
        }));
    }
    canvas::opened_by(from, candidates)
}

pub(crate) fn read_canvas(daemon: &DaemonId, pane: &PaneId) -> Result<CanvasRead, Refusal> {
    channel(daemon).map_err(Refusal::Declined)?.read_canvas(pane)
}

pub(crate) fn write_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
    document: CanvasDocument,
) -> Result<u64, Refusal> {
    let channel = channel(daemon).map_err(Refusal::Declined)?;
    let written =
        submit_on(channel.as_ref(), &BackendIntent::WriteCanvas { pane: pane.clone(), document })?;
    written.canvas_revision.ok_or_else(|| Refusal::Unanswered {
        detail: "the backend acknowledged the canvas write without a revision".into(),
        made: None,
    })
}

/// Reads a pane back, and changes nothing.
///
/// A round trip at the moment somebody asks: a pane's output never enters the core, so there is
/// nothing held here to answer from. The
/// channel is taken and the lock dropped before the request goes, because a read is a round
/// trip and holding the session across one stalls every event arriving from every other
/// daemon.
pub(crate) fn read_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    scope: Scope,
) -> Result<PaneText, String> {
    let channel = channel(daemon)?;
    // Counted here as well, so `rows` is the count `docs/cli/agents.md` promises whatever a
    // backend handed back: one that cannot read from the end sends everything.
    let rows = match scope {
        Scope::Newest(rows) => rows,
        Scope::Turn => 0,
    };
    channel
        .read(pane, scope)
        .map(|read| read.tail(rows))
        .map_err(|refusal| format!("the daemon {daemon} would not read pane {pane}: {refusal}"))
}

/// A pane's screen as its daemon captured it, encoded, and changes nothing. A round trip at the
/// moment somebody asks, with the session let go before it, as [`read_pane`] is.
pub(crate) fn capture_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    base: Option<&str>,
) -> Result<Vec<u8>, String> {
    channel(daemon)?
        .capture(pane, base)
        .map_err(|refusal| format!("the daemon {daemon} would not capture pane {pane}: {refusal}"))
}

/// A port a pane listens on, as this machine reaches it.
pub(crate) struct PanePort {
    pub(crate) address: std::net::SocketAddr,
    /// The forward made for this ask, which is the asker's to remove if it goes unused.
    pub(crate) made: Option<String>,
    /// Whether `address` reaches the port from the pane that asked, or this machine when none
    /// did: a pane on an SSH machine cannot reach this machine's end of a forward.
    pub(crate) reachable_from_asker: bool,
}

/// Finds the port `pane` listens on and, for a pane on an SSH machine, forwards it here for as
/// long as the pane is open.
pub(crate) fn forward_pane_port(
    daemon: &DaemonId,
    pane: &PaneId,
    requested: Option<u32>,
    from: &str,
) -> Result<PanePort, String> {
    let (remote_socket, asker_remote) = {
        let state = poison::lock(&SESSION, "session");
        let asker_remote = !from.is_empty()
            && state.locate(&PaneId::new(from)).is_some_and(|(origin, _)| state.remote(&origin));
        if asker_remote && from != pane.as_str() {
            return Err("an SSH pane can open a port only from its own process tree".into());
        }
        let remote_socket = if state.remote(daemon) {
            Some(state.daemon_socket(daemon).ok_or("the pane's SSH link is no longer attached")?)
        } else {
            None
        };
        (remote_socket, asker_remote)
    };
    let ports = channel(daemon)?.listen_ports(pane).map_err(|why| why.to_string())?;
    let port = choose_forward_port(&ports, requested)?;
    let Some(socket) = remote_socket else {
        return Ok(PanePort { address: port, made: None, reachable_from_asker: !asker_remote });
    };
    let forward = machine_links::prepare_forward(daemon, pane, socket, port)?;
    Ok(PanePort {
        address: std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, forward.local_port)),
        made: forward.made,
        reachable_from_asker: !asker_remote,
    })
}

/// Removes a forward this window made for a pane's port and could not use.
pub(crate) fn remove_forward(id: &str) {
    if let Err(why) = machine_links::remove_forward(id.to_string()) {
        log::warn(
            "forward.release_failed",
            fields! {
                "forward" => id.to_string(),
                "why" => why,
                "impact" => "a forward made for a browser that could not be opened is still \
                             listening on this machine",
                "check" => "`muster forward list`, and `muster forward remove ID`",
            },
        );
    }
}

/// Lets go of the forwards opened for panes of `daemon` that have closed: `closed`, or with none
/// named, every one the daemon's mirror no longer holds. Only for a daemon on an SSH machine,
/// the only kind a forward is made for, and only from a mirror that holds all of its panes.
fn release_closed_forwards(daemon: &DaemonId, closed: Option<&PaneId>) {
    let live: BTreeSet<PaneId> = {
        let state = poison::lock(&SESSION, "session");
        if !state.remote(daemon) {
            return;
        }
        let Some(backend) = state.backends.get(daemon) else { return };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected || mirror.restoring() || mirror.stopping() {
            return;
        }
        mirror.panes().map(|pane| pane.id.clone()).collect()
    };
    match closed {
        Some(closed) => {
            let closed = closed.clone();
            machine_links::release_forwards(daemon, move |pane| *pane == closed);
        }
        None => machine_links::release_forwards(daemon, move |pane| !live.contains(pane)),
    }
}

fn choose_forward_port(
    ports: &[std::net::SocketAddr],
    requested: Option<u32>,
) -> Result<std::net::SocketAddr, String> {
    if let Some(requested) = requested {
        return ports
            .iter()
            .copied()
            .find(|address| u32::from(address.port()) == requested)
            .ok_or_else(|| format!("this pane is not listening on port {requested}"));
    }
    match ports {
        [port] => Ok(*port),
        [] => Err("this pane has no TCP listener on loopback".into()),
        _ => Err(format!(
            "this pane listens on ports {}. Choose one with --port.",
            ports.iter().map(|address| address.port().to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// What the prompt of a pane's agent holds, as its daemon reads it: nothing when it is empty,
/// cannot be read, or the daemon cannot be asked, since this only ever holds a send back.
pub(crate) fn prompt_of(daemon: &DaemonId, pane: &PaneId) -> Option<String> {
    channel(daemon).ok()?.prompt(pane).ok().flatten()
}

/// Every daemon Muster has started on this machine, checked, and marked where this window is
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
        records::census(&directory)
            .into_iter()
            .map(|found| {
                let here = attached.contains(&found.socket);
                (found, here)
            })
            .collect(),
    )
}

/// The way to one daemon, or why there is not one.
fn channel(daemon: &DaemonId) -> Result<Arc<dyn BackendChannel>, String> {
    poison::lock(&SESSION, "session").channel_of(daemon).ok_or_else(|| {
        format!(
            "the daemon {daemon} is in this window's composition and is not being followed, \
                 which is a bug in the core rather than a state to recover from"
        )
    })
}

/// Points every attached pane at typing settings that have just been read again.
///
/// Every pane or none, which is the whole reason this exists rather than only setting the
/// static: a reload that reached the static alone would take effect on panes opened afterwards
/// and leave the rest as they were, so what `option_as_alt` meant would depend on when each
/// pane happened to be opened.
///
pub(crate) fn reset_pane_input(settings: &PaneInputSettings) {
    set_pane_input(settings.clone());

    let panes: Vec<Arc<AttachedPane>> = {
        let session = poison::lock(&SESSION, "session");
        session.panes.values().flat_map(|panes| panes.values().map(Arc::clone)).collect()
    };
    for held in &panes {
        held.input.resettle(settings);
    }
    log::info("config.reload.typing", fields! { "panes" => panes.len().to_string() });
}

/// One press of a font-size chord, on the pane the keyboard is on.
///
/// The offset is saturated by the setter rather than refused there. Somebody holding the key
/// down is asking to keep going, and the honest answer at the end of the range is text that
/// stops growing - not a refusal for a keystroke they cannot see the result of anyway.
///
/// Nothing is announced on its own. The size rides on the pane in the view, so the publish
/// below is what tells the shell - and it is the same publish that would have told it about
/// the pane appearing in the first place.
pub(crate) fn adjust_font_size(window: WindowId, change: FontSizeChange) -> Result<(), String> {
    let (pane, offset) = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(region) = session.windows[window].composition.focused_region() else {
            return Err(no_pane_to_size());
        };
        let Some(pane) = region.pane.clone() else { return Err(no_pane_to_size()) };
        let pane = PaneKey::new(&region.daemon, &pane);
        let offset = session.font_sizes.adjust(&pane, change);
        (pane, offset)
    };
    log::info(
        "pane.font_size",
        fields! { "pane" => pane.to_string(), "offset" => offset.to_string() },
    );
    publish("font_size");
    Ok(())
}

fn no_pane_to_size() -> String {
    "no pane has this window's keyboard, so there was no text to size. Text size is per pane \
     now, and this chord means the pane in front of you - the attach failed earlier, or the \
     pane it succeeded on exited."
        .to_string()
}

/// The shell's word that this process is going away, acted on before its bridges are killed.
///
/// The other windows hear it first, even if ending the sessions runs long. This window keeps
/// its tabs: its agents are still running, and reopening it comes back to them - unless ending
/// them is what was asked.
pub(crate) fn quitting(close_sessions: bool) {
    {
        let mut session = poison::lock(&SESSION, "session");
        // Quitting is not closing: every window stays open in the record, which is what the next
        // launch reopens (mip/0006-one-process.md, section 4). Ending the sessions is the
        // exception, because the tabs go with them, and a window brought back onto tabs that are
        // gone is an empty window asking for a fresh one.
        if close_sessions {
            let names: Vec<WindowName> =
                session.windows.values().map(|window| window.name.clone()).collect();
            for name in &names {
                session.holding.close(name);
            }
        }
        session.quitting = true;
        conversation::forget_gone_boxes(&mut session);
        session.boxes.save();
        // What changed in the last second, a message box's draft above all, is otherwise written
        // down only once it has been still for that second, which a quit does not wait for.
        for window in session.windows.ids() {
            save(&mut session, window);
        }
    }
    let coordinator = machine_links::take_coordinator();
    end_window_forwards();
    if close_sessions {
        let (remote, local): (Vec<_>, Vec<_>) = {
            let session = poison::lock(&SESSION, "session");
            session
                .backends
                .iter()
                .map(|(id, backend)| {
                    (backend.remote_host.is_some(), id.clone(), backend.socket_path.clone())
                })
                .partition(|(remote, _, _)| *remote)
        };
        let sockets = |ends: Vec<(_, _, _)>| {
            ends.into_iter().map(|(_, id, socket)| (id, socket)).collect::<Vec<_>>()
        };
        close_daemons(&sockets(remote), coordinator.as_deref());
        close_daemons(&sockets(local), None);
    }
}

/// A normal quit gives back this process's window forwards. The daemons keep their links.
fn end_window_forwards() {
    let forwards: Vec<_> = {
        let mut session = poison::lock(&SESSION, "session");
        session.backends.values_mut().filter_map(|backend| backend.reverse.take()).collect()
    };
    let ending: Vec<_> =
        forwards.into_iter().map(|forward| std::thread::spawn(move || drop(forward))).collect();
    for ended in ending {
        let _ = ended.join();
    }
}

/// Asks every daemon this window is attached to stop, and says what came of it.
///
/// A stop request rather than a signal, because a signal is not available: Muster puts a daemon
/// it starts in a session of its own so that quitting cannot take the agents with it, and a
/// daemon on another machine has no pid here at all. The socket is the only handle, and it is
/// the better one - it gives a pane's process a catchable SIGHUP and a moment to act in rather
/// than a SIGKILL (kan a_28YghIUw2).
///
/// A longer timeout than an ordinary request. This is a daemon tearing down every pane it
/// holds, and the alternative to waiting is reporting a failure for a stop that worked.
///
/// A daemon that will not answer is reported and left. It is still running, its agents are
/// still going, and the honest thing is to say which one rather than to insist - `muster
/// window` names every daemon and its socket, which is what makes ending one by hand safe.
fn close_daemons(daemons: &[(DaemonId, String)], coordinator: Option<&Path>) {
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
    let (mut stopped, mut refused) = (0usize, Vec::new());
    for (daemon, socket_path) in daemons {
        let result = match coordinator {
            Some(coordinator) => machine_links::stop(coordinator, daemon, socket_path),
            None => launch::stop(socket_path.as_ref(), PATIENCE),
        };
        match result {
            Ok(()) => stopped += 1,
            Err(failure) => {
                refused.push(daemon.to_string());
                log::warn(
                    "quit.session.kept",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "socket" => socket_path.clone(),
                        "detail" => failure,
                        "impact" => "this machine's session is still running with its agents \
                                     in it, although quitting was asked to end it",
                        "check" => "whether that daemon is answering at all - `muster daemons` \
                                    names its socket, and `lsof <socket>` the process holding \
                                    it, which ends it by hand",
                    },
                );
            }
        }
    }
    log::info(
        "quit.sessions.closed",
        fields! {
            "stopped" => stopped.to_string(),
            "kept" => refused.len().to_string(),
            "refused" => refused.join(","),
        },
    );
}

/// Tells the shell what the window should be showing of itself.
///
/// Sent whole and sent on startup as well as on every change, so a shell holds no default of
/// its own. A shell that guessed would be a second answer to a question the core owns, and
/// the two would disagree the first time the default moved.
fn announce_presentation(window: &WindowName, presentation: &Presentation) {
    ffi::emit(
        &Event::new(event::Payload::PresentationChanged(PresentationChanged {
            sidebar: presentation.sidebar,
            sidebar_width: presentation.sidebar_width,
            hidden_collapsed: presentation.hidden_collapsed,
            needs_you_folded: presentation.needs_you_folded,
        }))
        .for_window(window.as_str()),
    );
}

/// Reports the person at the desk to every daemon on this machine now, rather than at the next
/// heartbeat: Muster coming forward or going behind, or somebody back at it, is soon acted on.
pub(crate) fn report_presence_now() {
    let session = poison::lock(&SESSION, "session");
    for backend in session.backends.values().filter(|backend| backend.remote_host.is_none()) {
        backend.follower.report_presence_now();
    }
}

/// Tells the daemon holding what asked that the shell showed the person it (MIP-10, section 4).
/// Information for the daemon's clients, so a daemon that is not there, or too old to keep it,
/// is told nothing and the shell is answered Ok all the same.
pub(crate) fn attention_shown(shown: &crate::proto::AttentionShown) {
    use muster_daemon_proto::shown::About;
    let about = if shown.group.is_empty() {
        About::Pane(shown.pane_id.clone())
    } else {
        About::Group(shown.group.clone())
    };
    let shown_as = match shown.shown_as() {
        crate::proto::AttentionShownAs::Banner => muster_daemon_proto::ShownAs::Banner,
        crate::proto::AttentionShownAs::Notification => muster_daemon_proto::ShownAs::Notification,
        crate::proto::AttentionShownAs::Unspecified => muster_daemon_proto::ShownAs::Unspecified,
    };
    let daemon = DaemonId::new(&shown.daemon_id);
    let session = poison::lock(&SESSION, "session");
    if let Some(backend) = session.backends.get(&daemon) {
        backend.follower.shown(muster_daemon_proto::Shown {
            about: Some(about),
            shown_as: shown_as.into(),
            why: shown.why.clone(),
        });
    }
}

/// The window gained or lost the OS's focus.
///
/// The one thing about attention no daemon can tell the core and no core can observe. What
/// it changes is which finished agents this window has seen, so only those panes are
/// re-announced and reported to their daemons - an agent-state change costs that change
/// rather than a walk of every pane (`architecture.md`, fast is a feature).
pub(crate) fn window_focused(window: WindowId, focused: bool) {
    let (noticed, focus, in_front) = {
        let mut session = poison::lock(&SESSION, "session");
        log::info(
            "window.focus",
            fields! { "focused" => focused, "window" => session.windows[window].name.to_string() },
        );
        // A window behind another losing focus says nothing about the one in front, and the
        // order the platform reports two windows trading places in is not one to rely on.
        if !focused && window != session.front {
            return;
        }
        let mut noticed = Noticed::default();
        let mut told = Vec::new();
        if focused {
            // Coming to the front is what makes this the window a tab nobody holds joins.
            let me = session.windows[window].name.clone();
            session.holding.focused(&me);
            // And the one whose panes count as seen, which attention and pane focus are told
            // before they hear it has focus, so what they notice is this window's panes.
            if session.front != window {
                session.front = window;
                let showing = session.view(window).showing().clone();
                noticed = session.attention.showing(showing);
                let keyboard = session.keyboard_key(window);
                told = session.pane_focus.keyboard(keyboard);
            }
        }
        let focusing = session.attention.window_focused(focused);
        noticed.settled.extend(focusing.settled);
        noticed.reported.extend(focusing.reported);
        noticed.withdrawn.extend(focusing.withdrawn);
        session.report_seen(&noticed.reported);
        told.extend(session.pane_focus.window_focused(focused));
        (noticed, session.focus_reports(told), session.attention.focused())
    };
    crate::presence::in_front(in_front);
    tell_focus(focus);
    for pane in &noticed.settled {
        announce_state(pane);
    }
    // A pane somebody has just looked at is not asking any more, whatever its state. That is
    // the same rule the border already follows and the reason a focused window showing a pane
    // never raised one in the first place.
    for pane in &noticed.withdrawn {
        announce_attention(pane, Attend::Withdrawn);
    }
    if focused {
        read_what_is_looked_at();
    }
    if focused && take_what_nobody_holds() {
        publish("holders");
    }
    announce_asking();
}

/// How much of one daemon's truth the core currently has.
///
/// Per daemon, because health is per connection. A window showing a laptop and a devenv has
/// two answers, and one of them going stale says nothing about the other - so a single
/// window-wide state would let a dropped VPN read as though every session had gone.
fn health(daemon: &DaemonId, health: Health, detail: &str) {
    // Here rather than at each call site, so that every path which tells the shell a machine
    // has gone tells the watchdog and every open watch too. A stale daemon takes its panes'
    // output with it and says so once, naming the machine; eight more rows saying each of its
    // panes stopped painting would bury the one that names the cause.
    watchdog::daemon_away(daemon, health == Health::Stale);
    let crossed = reachable(daemon, health == Health::Connected);
    let heard = DaemonHealth { daemon: daemon.clone(), health, detail: detail.to_string() };
    ffi::emit(&Event::new(event::Payload::BackendHealth(convert::backend_health(&heard))));
    watch::publish(&Seen::Health(heard));
    if let Some(panes) = crossed {
        for pane in &panes {
            announce_state(pane);
        }
        for (pane, attend) in requiet_helpers() {
            announce_attention(&pane, attend);
        }
        announce_asking();
        if health != Health::Connected {
            starting_again::gone(daemon);
        }
    }
}

/// Tells each helper again whether it is quiet when the pane `change` is about gained or lost its
/// agent, since a maker with no agent hears nothing.
fn requiet_if_an_agent_came_or_went(change: &Change) {
    let (Change::PaneAdded(pane) | Change::PaneRelabelled(pane) | Change::PaneRemoved { pane, .. }) =
        change
    else {
        return;
    };
    if poison::lock(&SESSION, "session").agent_came_or_went(pane) {
        for (pane, attend) in requiet_helpers() {
            announce_attention(&pane, attend);
        }
        announce_asking();
    }
}

/// Tells attention again whether each helper is quiet, once a machine starts or stops answering
/// or an agent comes into or leaves a pane: a helper asks the person while its maker cannot be
/// reached, or has no agent to hear it.
fn requiet_helpers() -> Vec<(PaneKey, Attend)> {
    let mut session = poison::lock(&SESSION, "session");
    let mut attended = Vec::new();
    for key in session.helpers() {
        let (quiet, finished) = (session.quiet(&key), session.finished_unseen(&key));
        let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
        if let Some(attend) = session.attention.quiet(&key, quiet, state, finished) {
            attended.push((key, attend));
        }
    }
    attended
}

/// Records whether the window can reach `daemon` now, and when that changed, returns every pane
/// it holds: each reads `unreachable` from the moment it stopped answering, or its own state
/// again once it answers, and asks for somebody only while it can be reached.
///
/// Only a crossing between answering and not counts, the rule a watch follows: stale and
/// disconnected are one fact here, and a stale daemon is announced again on every reconnect it
/// tries.
fn reachable(daemon: &DaemonId, answering: bool) -> Option<Vec<PaneKey>> {
    let mut session = poison::lock(&SESSION, "session");
    let crossed = if answering {
        session.unreachable_since.remove(daemon).is_some()
    } else if session.unreachable_since.contains_key(daemon) {
        false
    } else {
        session.unreachable_since.insert(daemon.clone(), clock::wall_clock_millis());
        true
    };
    if !crossed {
        return None;
    }
    session.attention.reachable(daemon, answering);
    let backend = session.backends.get(daemon)?;
    let mirror = poison::lock(&backend.mirror, "mirror");
    Some(mirror.panes().map(|pane| PaneKey::new(daemon, &pane.id)).collect())
}

/// Tells a window that has just opened how each daemon's connection stands.
///
/// [`health`] announces a change once, to the windows open at the time, so a window opened after
/// the last change would hear nothing - and its title reads a daemon it has heard nothing about
/// as disconnected. This answers from each mirror, and sends while holding it: a change is
/// written to the mirror before it is announced, so one racing this is announced after it
/// rather than overtaken by a copy from before it.
///
/// A daemon still being attached is `connecting`, which is what a window open at the time was
/// told, unless its mirror already says it has connected.
fn tell_window_each_health(window: WindowId) {
    let session = poison::lock(&SESSION, "session");
    let name = session.windows[window].name.to_string();
    let attaching = poison::lock(&ATTACHES, "attaches").under_way.clone();
    let tell = |health: crate::proto::BackendHealth| {
        ffi::emit(&Event::new(event::Payload::BackendHealth(health)).for_window(name.clone()));
    };
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected && attaching.contains(daemon) {
            tell(attaching::connecting_health(daemon));
        } else {
            tell(convert::backend_health(&DaemonHealth {
                daemon: daemon.clone(),
                health: mirror.health(),
                detail: mirror.health_detail().to_string(),
            }));
        }
    }
    for daemon in attaching.iter().filter(|daemon| !session.backends.contains_key(*daemon)) {
        tell(attaching::connecting_health(daemon));
    }
}

/// The moment the pane becomes typeable: its bridge said `attached`, heard on the thread that
/// reads the bridge's link.
fn typeable(daemon: &DaemonId, pane: &PaneId) {
    let key = PaneKey::new(daemon, pane);
    // Something is painting this pane again, so the next bridge to stop is news.
    poison::lock(&DARK, "dark-panes").remove(&key);
    watchdog::typeable(&key);
    ffi::emit(&Event::new(event::Payload::PaneTypeable(PaneTypeable {
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
    })));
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
        assert_eq!(joined("a.", None), "a.");
    }

    use super::*;

    #[test]
    fn a_bootstrap_passes_a_canvas_reset_to_the_shell() {
        use prost::Message;

        static RECEIVED: Mutex<Option<crate::proto::CanvasChanged>> = Mutex::new(None);

        extern "C" fn on_event(bytes: *const u8, len: usize) {
            // SAFETY: the seam owns the bytes and keeps them live for this call.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
            if let Ok(Event { payload: Some(event::Payload::CanvasChanged(changed)), .. }) =
                Event::decode(bytes)
            {
                *RECEIVED.lock().unwrap() = Some(changed);
            }
        }

        let _turn = crate::testing::fresh_session();
        ffi::muster_set_event_callback(Some(on_event));
        announce(
            &DaemonId::new("local"),
            Notice::Bootstrapped {
                changes: vec![Change::CanvasChanged {
                    pane: PaneId::new("p1"),
                    revision: 7,
                    reset: true,
                }],
                unreadable: 0,
            },
        );
        ffi::muster_set_event_callback(None);
        let changed = RECEIVED.lock().unwrap().take().expect("the shell received the reset");
        assert_eq!(changed.daemon_id, "local");
        assert_eq!(changed.pane_id, "p1");
        assert_eq!(changed.revision, 7);
        assert!(changed.reset);
    }

    #[test]
    fn a_pending_tree_write_cannot_reach_a_later_sessions_daemon_with_the_same_name() {
        use muster_core::mirror::backend::CopyNode;
        use muster_harness::Daemon as TestDaemon;
        use muster_harness::requests::{create, in_new_tab, make, snapshot};
        use prost::Message;

        let turn = crate::testing::fresh_session();
        let original = TestDaemon::start_built();
        let replacement = TestDaemon::start_built();
        for daemon in [&original, &replacement] {
            make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
        }
        let open = |daemon: &TestDaemon| {
            use crate::proto::{OpenWindow, Request, Response, Startup, request, response};

            for payload in [
                request::Payload::Startup(Startup {
                    config_path: daemon.muster_config().to_string_lossy().into_owned(),
                    ..Startup::default()
                }),
                request::Payload::OpenWindow(OpenWindow::default()),
            ] {
                let reply = crate::dispatch(&Request::new(payload).encode_to_vec());
                let reply = Response::decode(reply.as_slice()).expect("the seam answers");
                assert!(!matches!(reply.payload, Some(response::Payload::Failure(_))), "{reply:?}");
            }
        };
        open(&original);
        let pending = {
            let session = poison::lock(&SESSION, "session");
            TabTreeCatchUp::new(
                &session,
                TabId::new("t1"),
                spanning::Write {
                    daemon: DaemonId::new("local"),
                    layout: muster_core::mirror::backend::CopyLayout::tiled(CopyNode::Own(
                        PaneId::new("p1"),
                    )),
                    zoomed: Some(PaneId::new("p1")),
                    generation: 1,
                    based_on: 0,
                    based_on_local_float_revision: 0,
                },
            )
        };
        turn.relaunch();
        open(&replacement);
        pending.submit();

        let actual = snapshot(&mut replacement.connect());
        let tab = actual.tabs.iter().find(|tab| tab.tab == "t1").expect("the replacement's tab");
        assert_eq!(tab.layout_generation, 0, "an earlier session wrote to the replacement daemon");
        assert_eq!(tab.zoomed, None, "an earlier session zoomed the replacement's pane");
    }

    fn refused_as(refusal: &str) -> muster_daemon_proto::Answer {
        let mut answer = muster_daemon_proto::Answer {
            reason: format!("refused as {refusal}"),
            detail: Some(muster_daemon_proto::answer::Detail::Msg(
                muster_daemon_proto::MsgAnswer {
                    refusal: refusal.to_string(),
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        answer.set_outcome(muster_daemon_proto::Outcome::Refused);
        answer
    }

    #[test]
    fn a_request_the_keeping_machine_never_answered_is_unknown_not_refused() {
        assert!(
            matches!(answered_as_human(refused_as("unanswered")), Err(Refusal::Unanswered { .. })),
            "a post the group's machine may have kept was taken as refused, so the window would \
             offer to send it again and the group could get it twice"
        );
        assert!(matches!(answered_as_human(refused_as("not_allowed")), Err(Refusal::Declined(_))));
    }

    #[test]
    fn a_group_the_human_is_no_longer_in_is_the_windows_picture_gone_stale() {
        for refusal in ["no_such_group", "not_a_member"] {
            assert!(
                matches!(answered_as_human(refused_as(refusal)), Err(Refusal::NotThere(_))),
                "{refusal} would leave a conversation of a group that is gone asking after it"
            );
        }
    }

    #[test]
    fn a_pane_is_told_the_window_socket_on_its_own_machine() {
        let window = Some("/Users/someone/.muster/state/command-1.sock".to_string());
        let here = pane_environment(window.clone(), None, false);
        assert_eq!(here.get(environment::WINDOW_SOCKET), window.as_ref());
        assert_eq!(
            here.get(environment::BROWSER),
            None,
            "local Mac panes should not override BROWSER"
        );

        let far = window_beside("/home/dev/.muster/daemon/dev-0123456789ab.sock", "w1w3r07bsd");
        assert_eq!(
            far.as_deref(),
            Some("/home/dev/.muster/daemon/window-dev-0123456789ab-w1w3r07bsd.sock"),
            "the window's socket over there does not say which install it belongs to"
        );
        let there = pane_environment(None, far.clone(), true);
        assert_eq!(
            there.get(environment::WINDOW_SOCKET),
            far.as_ref(),
            "a devenv pane was not told where the window answers on its own machine, so \
             `muster` there cannot drive the window it is drawn in"
        );
        assert_eq!(
            there.get(environment::BROWSER).map(String::as_str),
            Some(environment::BROWSER_VALUE),
            "a remote SSH pane must get BROWSER=muster-open"
        );
    }

    #[test]
    fn two_concurrent_sidebar_toggles_both_apply() {
        let _turn = crate::testing::fresh_session();
        let window = WindowId::default();
        let rounds = 50;
        let mut lost = 0;
        for _ in 0..rounds {
            let before = poison::lock(&SESSION, "session").windows[window].presentation.sidebar;
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let other = Arc::clone(&barrier);
            let thread = std::thread::spawn(move || {
                other.wait();
                toggle_sidebar(window);
            });
            barrier.wait();
            toggle_sidebar(window);
            thread.join().unwrap();
            let after = poison::lock(&SESSION, "session").windows[window].presentation.sidebar;
            if after != before {
                lost += 1;
            }
        }
        assert_eq!(lost, 0, "lost one of two concurrent sidebar toggles in {lost}/{rounds} rounds");
    }

    #[test]
    fn stopped_evening_preserves_unanswered_and_declines_refusals() {
        let daemon = DaemonId::new("local");
        let tab = TabId::new("t1");
        let unanswered = stopped_evening(
            &daemon,
            &tab,
            1,
            2,
            &Refusal::Unanswered { detail: "timed out".to_string(), made: None },
        );
        assert!(
            matches!(unanswered, Refusal::Unanswered { ref detail, made: None } if detail.contains("did not answer about divider 1 of 2")),
            "expected Refusal::Unanswered, got {unanswered:?}"
        );
        let declined =
            stopped_evening(&daemon, &tab, 1, 2, &Refusal::Declined("bad path".to_string()));
        assert!(
            matches!(declined, Refusal::Declined(ref detail) if detail.contains("refused divider 1 of 2")),
            "expected Refusal::Declined, got {declined:?}"
        );
    }

    #[test]
    fn record_tree_refusal_prefers_unanswered_over_declined() {
        let mut refused = None;
        record_tree_refusal(&mut refused, Refusal::Declined("stale".to_string()));
        record_tree_refusal(
            &mut refused,
            Refusal::Unanswered { detail: "timed out".to_string(), made: None },
        );
        assert!(
            matches!(refused, Some(Refusal::Unanswered { ref detail, made: None }) if detail == "timed out"),
            "expected Unanswered to win over Declined, got {refused:?}"
        );
    }
}
