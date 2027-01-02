//! What this process is holding open: daemons, their mirrors, and the attached panes.
//!
//! The runtime half of composition. Which daemons are attached and what each region shows
//! is a record in the core, judged by `composition.json` with no socket in sight; what is
//! here is the part that genuinely needs one - a follower per daemon, a bound socket per pane,
//! and the threads behind both.
//!
//! Keyed by daemon and by pane throughout, because both are plural: one window can show a
//! laptop and a devenv side by side. When daemons named their own panes, two of them both
//! handed out `w1:p1`; a pane's name is Zeno's now and unique across machines, and the daemon
//! in the key is what says which machine to ask.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use zeno_core::attention::{Attention, GroupKey};
use zeno_core::canvas::CanvasPolicyMode;
use zeno_core::composition::{
    Daemon, DaemonId, Endpoint, FontSizes, PaneKey, RegionId, Saved, WindowName,
};
use zeno_core::config::Config;
use zeno_core::daemon_settings::DaemonSettings;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::input::{HeldKeys, ImageInput, InputSink, PaneInput};
use zeno_core::intent::{BackendChannel, BackendIntent, NewPane, PanePlacement, Refusal};
use zeno_core::link_latency::LinkLatency;
use zeno_core::message_groups::MessageGroup;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::mirror::{Health, Mirror};
use zeno_core::names::Minter;
use zeno_core::pane_focus::PaneFocus;
use zeno_core::problems::Severity;
use zeno_core::reconnect;
use zeno_core::respawn::Respawns;
use zeno_daemon_client::backend::{DaemonBackend, DaemonInput};
use zeno_daemon_client::control::Pending;
use zeno_daemon_client::follow::{Follower, Following};
use zeno_daemon_client::launch;
use zeno_ssh::WindowForward;

use crate::bridge_link::{PaneLink, Reports};
use crate::holding::Holding;
use crate::proto::{BannersChanged, Event, RosterChanged, ShutWindow, ViewChanged, event};
use crate::watch;
use crate::{command, ffi, watchdog};

pub(crate) mod attaching;
mod attention;
pub(crate) mod banners;
pub(crate) mod quick_terminal;

pub(crate) use attention::{
    DaemonHealth, PaneAgent, agents, answer_as_human, answered_as_human, ask_as_human,
    attention_shown, daemon_health, describe_pane, mark_unread, mark_unread_refused,
    most_urgent_asking, report_presence_now, set_notifications, window_focused,
};
use attention::{
    announce_asking, announce_attention, announce_groups, announce_question, announce_state,
    attended, group_message, health, human_noticed, read_what_is_looked_at, report_again,
    requiet_every_helper, requiet_helpers_of, tell_focus, tell_window_each_health,
    tell_window_each_state,
};
mod bridges;
pub(crate) mod canvas_bridge;
pub(crate) mod canvas_errors;
pub(crate) mod canvas_navigation;
pub(crate) mod conversation;
pub(crate) mod copy_mode;
mod intents;
pub(crate) mod overlays;

pub(crate) use intents::{
    Adoptees, Beside, Keyboard, NotAdopted, adopt_helpers, arrange_pane, callsign, close_tab,
    closed_panes, equalize, hide_helpers, hide_pane, hide_tab, home, is_hidden,
    move_pane_to_new_tab, move_pane_to_tab, move_tab, newest_closed, rename_tab, set_split_ratio,
    set_tab_color, show_helpers, show_pane, submit, submit_from, tab_is_hidden,
};
use intents::{bring_back_tab_of, submit_on};

use bridges::{DARK, ask_for_bridges_again, typeable};
pub(crate) use bridges::{bridge_ended, bridge_exited, bridge_stalled, bridge_started, reattach};
pub(crate) mod daemon_overlays;
pub(crate) mod lifecycle;
pub(crate) mod link_loads;
pub(crate) mod link_rules;
pub(crate) mod machine_links;
mod navigation;
mod notices;
mod other_installs;
mod pane_io;
mod pane_questions;

pub(crate) use overlays::{attached_as, identity};
pub(crate) use pane_io::{
    ImageDestination, OpenUrlContext, adjust_font_size, answer_plugin_prompt, attached_pane,
    cancel_copy_on, cancel_image, canvas_opened_by, canvas_with_keyboard, capture_pane,
    catalog_actions, context_menu_actions, drop_files, emit_canvas, file_at, find_in_list,
    find_pane, forward_link_port, forward_pane_port, image_destination, image_held,
    image_queued_inputs, is_open_as, is_remote, keyboard_pane, lua_backend, open_url_context,
    plugin_actions, program_url_context, prompt_of, read_canvas, read_pane,
    refetch_policy_canvases, registers_plugin_action, remove_forward, require_grid, require_links,
    require_state, require_terminal, reset_pane_input, run_plugin_action, send_to_pane,
    send_when_idle, takes_drops, type_opens_on, write_canvas,
};
use pane_io::{
    cancel_all_images, cancel_closed_images, clipboard_writes_allowed, release_closed_forwards,
};

pub(crate) mod patience;
use patience::patience;

use notices::{announce, tell_closed_parents_later};
pub(crate) use notices::{partner_notice_progress, partner_refresh_progress};

pub(crate) use navigation::{
    Resolved, a_window_is_open, address, address_panes, ask_for_window, cannot_open_onto, disarm,
    focus, focus_pane_at, focus_tab, focus_unless_moved, focus_without_waiting, going_to,
    keyboard_moves_by_hand, keyboard_unmoved_since, not_reopened, note_keyboard_moved_by_hand,
    press_numbered_chord, raise, resolve, step, step_in_roster, step_tab, walk_focus,
};
pub(crate) mod arrangements;
mod partners;
pub(crate) mod posting;
pub(crate) mod problems;
mod publish;
mod queries;
mod reach;
pub(crate) mod zoom;

pub(crate) use queries::{
    WindowNow, attached_daemons, cwd_of, daemon_census, daemon_holding, daemon_holding_tab,
    daemons_without_plugins, first_attached_daemon, first_local_daemon, focused_daemon,
    focused_pane, focused_pane_on, holding_nothing, is_attaching, is_configured, is_following,
    keyboard_in_tab, locate, pane_in_part, parent, tab_of, tab_of_pane, why_no_pane, window,
    window_name,
};
use queries::{following_anything, has_spoken, local_daemon_to_fill_from, panes_followed};

use publish::{
    announce_presentation, arrangement_path, publish, save_all, saved_arrangement,
    saved_window_arrangement, set_sidebar,
};
pub(crate) use publish::{
    announce_roster, announce_rosters, saved_presentation, set_helpers_open, set_hidden_collapsed,
    set_needs_you_folded, set_sidebar_width, set_tab_folded, set_window_frame, toggle_sidebar,
};
mod spanning_tabs;
mod starting_again;
mod tree_writes;
mod unconfirmed_panes;

pub(crate) use spanning_tabs::{
    Arriving, arrive, floating_tab, remove_from_tab, reopen_pane, set_floating, tree_cannot_place,
};
use spanning_tabs::{
    Departure, catch_up_tab_color, catch_up_tab_colors, catch_up_tab_names, catch_up_tab_trees,
    move_departed_parts, rearrange, rearranged_as_tree, tab_color_parts,
};

use reach::{
    Handover, Here, Reached, app_gone, hand_over_before_following, hand_over_later,
    pane_environment, reach, start_here,
};

use attaching::{
    APPLIED_DAEMONS, ATTACH_ENDED, ATTACHES, FIRST_SNAPSHOT, Implicitly, SET_GRACE, Unattached,
    attaching_anything, follow_implicitly_if_nothing_else, restore_late, runnable_daemon_binary,
    wait_for_attaches,
};
use lifecycle::{
    open_a_tab_if_the_window_is_empty, say_this_window_is_open,
    show_what_each_window_was_asked_for, take_what_nobody_holds,
};
pub(crate) mod ssh_latency;
pub(crate) mod startup;
pub(crate) mod telemetry;
pub(crate) mod telemetry_gather;
mod window;
mod window_floats;
mod workspace_sync;
pub(crate) use window_floats::{change as set_window_float, float_place};
pub(crate) use workspace_sync::{report_displays, set_frame_settle};

use window::{Lifecycle, Sent, Windows};
pub(crate) use window::{Window, WindowId, has_open_window};

use problems::{
    clear_problem, raise_problem, reconcile_sidebar_with_problems, tell_window_each_problem,
};

use startup::{
    carried, commands_path, daemon_binary, daemon_records_path, machine_colors, pane_input,
    platform_locale, set_pane_input,
};

/// What Zeno calls the daemon it found for itself.
///
/// The name for the one nobody named. A config file that lists daemons names its own, and
/// this is what a config-less Zeno calls the daemon on this machine.
const LOCAL: &str = "local";

/// What each daemon is told about this window's settings (`zeno_core::daemon_settings`),
/// held for daemons reached later and sent to every one followed now whenever it changes.
static SETTINGS: Mutex<Option<DaemonSettings>> = Mutex::new(None);

pub(crate) fn set_daemon_settings(
    settings: DaemonSettings,
    links: Vec<zeno_core::link_rules::ConfigLinkRule>,
) {
    update_daemon_settings(settings, links, false);
}

pub(crate) fn update_daemon_settings(
    mut settings: DaemonSettings,
    links: Vec<zeno_core::link_rules::ConfigLinkRule>,
    reload_plugins: bool,
) -> Vec<(DaemonId, Pending)> {
    // Stored under the session's lock, which `follow` holds while it reads these: a daemon
    // reached in between is told either by the loop here or by the value it reads.
    let mut session = poison::lock(&SESSION, "session");
    let mut previous = poison::lock(&SETTINGS, "daemon-settings");
    // Minted even with no plugin code of the person's own: a push carrying one is how this
    // machine's daemon knows it is the workstation, which its built-in plugins need too.
    settings.link_rules_generation = previous
        .as_ref()
        .filter(|previous| {
            previous.plugin_code == settings.plugin_code
                && previous.plugin_settings == settings.plugin_settings
        })
        .map_or_else(
            || poison::lock(&session.minter, "names").plugin_push(),
            |previous| previous.link_rules_generation.clone(),
        );
    session.link_rules = links;
    let plugins = session
        .backends
        .iter()
        .filter_map(|(daemon, backend)| {
            let sent = backend.follower.configure_with_plugin_reload(&settings, reload_plugins)?;
            Some((daemon.clone(), sent))
        })
        .collect();
    *previous = Some(settings);
    plugins
}

pub(crate) fn daemon_settings() -> Option<DaemonSettings> {
    poison::lock(&SETTINGS, "daemon-settings").clone()
}

pub(crate) fn set_open_urls(open_urls: zeno_core::config::OpenUrls) {
    poison::lock(&SESSION, "session").open_urls = open_urls;
}

/// Whether `config.toml` allows `zeno open` to open URLs in the desktop browser.
pub(crate) fn open_urls_allowed() -> bool {
    poison::lock(&SESSION, "session").open_urls.allowed()
}

pub(crate) fn set_release_track(track: zeno_core::config::ReleaseTrack) {
    poison::lock(&SESSION, "session").release_track = track;
}

pub(crate) fn release_track() -> zeno_core::config::ReleaseTrack {
    poison::lock(&SESSION, "session").release_track
}

/// Records `canvas_policy` from `config.toml`, and says whether that changed it.
pub(crate) fn set_canvas_policy(mode: CanvasPolicyMode) -> bool {
    let mut session = poison::lock(&SESSION, "session");
    let changed = session.canvas_policy != mode;
    session.canvas_policy = mode;
    changed
}

pub(crate) fn canvas_policy() -> CanvasPolicyMode {
    poison::lock(&SESSION, "session").canvas_policy
}

/// Where the first window's arrangement is written, as Startup says.
pub(crate) fn set_state_path(path: &str) {
    let mut session = poison::lock(&SESSION, "session");
    let first = session.front;
    session.windows[first].arrangement =
        (!path.is_empty()).then(|| arrangements::Arrangement::at(path));
}

/// Says where every window writes which window holds each tab, and which window this is.
///
/// Named after its arrangement, so a window that is reopened is the same window and comes back
/// to its tabs (MIP-2, Fencil: tab-belongs-to-one-window). The socket is how other windows tell
/// whether this one is open.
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

/// One for the process, since every window's panes are typed into from the same keyboard.
static KEYS_HELD_FOR_TYPES: LazyLock<Arc<HeldKeys>> = LazyLock::new(Arc::default);

pub(crate) fn keys_held_for_types() -> &'static HeldKeys {
    &KEYS_HELD_FOR_TYPES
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
    /// Whether Zeno started this daemon rather than attaching to one already answering.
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
    /// This machine's daemon, for one Zeno manages, which it starts again if it stops
    /// answering.
    here: Option<Here>,
    /// How long it has been taking to answer, for one on an SSH machine.
    latency: LinkLatency,
}

pub(crate) fn relay_socket(
    target: &crate::proto::relay_daemon_control::Target,
) -> Result<String, String> {
    use crate::proto::relay_daemon_control::Target;

    match target {
        Target::SshForwards(_) => {
            machine_links::coordinator().map(|socket| socket.to_string_lossy().into_owned())
        }
        Target::PluginDaemonId(daemon) => {
            let session = poison::lock(&SESSION, "session");
            session
                .backends
                .get(&DaemonId::new(daemon))
                .map(|backend| backend.socket_path.clone())
                .ok_or_else(|| format!("this window is attached to no daemon called {daemon}"))
        }
    }
}

pub(crate) fn same_machine(caller: Option<&DaemonId>, destination: &DaemonId) -> bool {
    let session = poison::lock(&SESSION, "session");
    let host =
        |id: &DaemonId| session.backends.get(id).map(|backend| backend.remote_host.as_deref());
    let caller = caller.map_or(Some(None), host);
    caller.is_some() && caller == host(destination)
}

/// Everything this process holds open, and the windows it holds it for.
#[derive(Debug, Default)]
pub(crate) struct Session {
    backends: BTreeMap<DaemonId, Backend>,
    link_rules: Vec<zeno_core::link_rules::ConfigLinkRule>,
    link_rules_candidate: Option<crate::proto::TerminalLinkRules>,
    /// The overlay preview of each rule in `link_rules_candidate` that has one, by its label.
    link_rule_overlays: BTreeMap<String, link_rules::RulePreview>,
    quick_terminal: quick_terminal::QuickTerminal,
    tab_color_generation: u64,
    pending_tab_metadata: spanning_tabs::PendingTabMetadata,

    /// Daemons a test has the window treat as speaking a protocol from before spanning trees,
    /// since the suite runs only daemons built from this commit (`crate::testing`).
    before_spanning: BTreeSet<DaemonId>,

    /// How many generations behind what it holds a test has asked the next change to a spanning
    /// tab to read every part's copy, one fewer each time, as a window does when that many newer
    /// writes land between reading the copies and writing the change (`crate::testing`).
    stale_reads: u32,

    /// Machines whose next write of a tab's tree a test has the window treat as refused, as a part
    /// that moved on or went away refuses one (`crate::testing`).
    refusing_tree_writes: BTreeSet<DaemonId>,

    /// Each machine's worker writing its copies of tabs spanning machines.
    tree_writers: tree_writes::Writers,

    /// Parts of tabs found taken out of their tab while their machine was unreachable, to be moved
    /// into a tab of their own once the session's lock is let go ([`Session::part_ways`]).
    departing: Vec<Departure>,

    /// Whether `zeno open` may open URLs in the desktop browser (`open_urls` in `config.toml`).
    open_urls: zeno_core::config::OpenUrls,

    /// Which releases an upgrade installs (`release_track` in `config.toml`).
    release_track: zeno_core::config::ReleaseTrack,

    /// What an HTML canvas may do (`canvas_policy` in `config.toml`).
    canvas_policy: CanvasPolicyMode,
    canvas_call_rates: canvas_bridge::CallRates,

    /// Nested rather than keyed by a pair, so that finding the pane a keystroke is for costs
    /// two lookups and no allocation - a pair key would have to be built, and building one
    /// means cloning both ids on a path that runs per keystroke.
    panes: BTreeMap<DaemonId, BTreeMap<PaneId, Arc<AttachedPane>>>,

    /// How the keys of a canvas reach its type, from the first one pressed in it. Its page gets
    /// the others from the web view.
    canvas_inputs: BTreeMap<DaemonId, BTreeMap<PaneId, Arc<PaneInput>>>,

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

    /// How many requests have moved a window's keyboard by hand: a click, a chord, a script's
    /// focus. One count for every window, since a count too high only skips a late focus where
    /// one too low takes the keyboard from somebody (`Keyboard::FollowsUnlessMoved`).
    keyboard_moves_by_hand: u64,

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

    /// The human's groups as the shell was last told them, so it is told only of a change.
    groups_sent: Vec<MessageGroup>,
    partners: BTreeMap<GroupKey, partners::Partner>,
    member_panes: BTreeMap<GroupKey, BTreeMap<String, PaneKey>>,

    /// The banners for messages to the human (`banners`), and what the shell was last told of
    /// them.
    banners: zeno_core::banners::Banners,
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

    /// What the workstation's daemon holds of the windows, and what it is owed.
    workspace: workspace_sync::Sync,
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
    copy_mode::reset();
    crate::image_paste::forget();
    let session = std::mem::take(&mut *poison::lock(&SESSION, "session"));
    drop(session);
    arrangements::drain();

    crate::presence::forget();
    startup::forget();
    unconfirmed_panes::forget();
    *poison::lock(&SET_GRACE, "grace") = None;
    *poison::lock(&SETTINGS, "daemon-settings") = None;
    problems::forget();
    ssh_latency::forget();
    overlays::forget();
    daemon_overlays::forget();
    starting_again::forget();
    telemetry::forget();
    telemetry_gather::forget();
    set_frame_settle(None);
    poison::lock(&DARK, "dark-panes").clear();

    // Not this file's, and here anyway: what needs resetting is a property of the process
    // rather than of a module, and a caller that had to remember three doors would eventually
    // remember two. The endpoint is given up by asking for nowhere, which is the same path a
    // shell configured with no socket takes.
    watchdog::forget_everything();
    watchdog::unset_deadlines();
    watch::forget_everyone();
    command::listen("");
    ffi::zeno_set_event_callback(None);
}

impl Session {
    /// How many generations behind a test has this read of a tab's copies be.
    fn take_stale_read(&mut self) -> u64 {
        let behind = self.stale_reads;
        self.stale_reads = behind.saturating_sub(1);
        behind.into()
    }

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
        self.tree_writers.close(daemon);
        daemon_overlays::stopped(daemon);
        // Each sends to the connection that goes now.
        self.canvas_inputs.remove(daemon);
        self.backends.remove(daemon)
    }

    fn follow(
        &mut self,
        daemon: &Daemon,
        reached: Reached,
        handing_over: Option<u64>,
    ) -> Result<Option<Arc<zeno_daemon_client::follow::Connection>>, String> {
        let id = daemon.id.clone();
        for window in self.windows.values_mut() {
            window.composition.attach_daemon(daemon.clone());
        }
        if self.backends.contains_key(&id) {
            return Ok(None);
        }

        let mirror = Arc::new(Mutex::new(Mirror::new()));
        let reporting = id.clone();
        let overlay_stream = daemon_overlays::starting(&id);
        let follower = Follower::start_with_overlays(
            Following {
                socket: reached.socket_path.clone().into(),
                client: format!("zeno {}", env!("CARGO_PKG_VERSION")),
                daemon: id.to_string(),
                remote: reached.remote_host.is_some(),
                runs_core_actions: true,
                patience: patience(zeno_daemon_client::follow::PATIENCE),
                handing_over,
            },
            Arc::clone(&mirror),
            Arc::new(move |notice| announce(&reporting, notice)),
            Some(overlay_stream),
        )
        .map_err(|error| {
            daemon_overlays::stopped(&id);
            format!("could not start following {id} ({error})")
        })?;
        if let Some(settings) = poison::lock(&SETTINGS, "daemon-settings").as_ref() {
            follower.configure(settings);
        }
        // The human is homed on the machine the app runs on (MIP-4, section 11; Fencil:
        // messaging-human-participant-and-home).
        if reached.remote_host.is_none() {
            follower.report_presence_from(crate::presence::source());
        }
        follower.measure(ssh_latency::measuring());
        let connection = follower.connection();
        daemon_overlays::started(&id, &connection);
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
        let open_panes = Arc::clone(&mirror);
        let images = Arc::new(ImageInput::checking(
            Arc::new(DaemonInput::new(Arc::clone(&connection), zeno_vt::key_code, description)),
            move |pane, reopened_after| {
                let mirror = poison::lock(&open_panes, "mirror");
                mirror.pane(pane).is_some_and(|pane| pane.episodes.reopened_after == reopened_after)
            },
        ));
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
                here: reached.here,
                latency: LinkLatency::default(),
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

    /// Whether a window here has a place for this pane, so that a bridge for it is this
    /// process's to start.
    fn draws(&self, pane: &PaneKey) -> bool {
        self.in_a_held_tab(pane)
            || self.window_floating(pane).is_some()
            || self.quick_terminal.owns_bridge(pane)
    }

    /// Whether this pane is in a tab no window shows.
    fn hidden(&self, daemon: &DaemonId, pane: &PaneId) -> bool {
        self.backends.get(daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror
                .pane(pane)
                .filter(|held| held.window_float.is_none())
                .and_then(|held| mirror.tab(&held.tab))
                .is_some_and(|tab| tab.hidden)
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
        self.return_from_conversations(daemon);
        workspace_sync::notice_emptied(self);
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
        // Every machine's, since a tab spans them and the keyboard may go back to another's pane.
        let mut mirrors: BTreeMap<&DaemonId, MutexGuard<'_, Mirror>> = self
            .backends
            .iter()
            .map(|(id, backend)| (id, poison::lock(&backend.mirror, "mirror")))
            .collect();
        let Some(mirror) = mirrors.get_mut(daemon) else { return };
        // Kept for the snapshot when incomplete, which clears them.
        let lone = if mirror.is_complete() { mirror.take_lone_panes() } else { BTreeMap::new() };
        let Some(mirror) = mirrors.get(daemon) else { return };

        for window in self.windows.values_mut() {
            let leaving = navigation::conversation_losing_its_tab(window, daemon, &lone);
            navigation::give_the_keyboard_back(window, &mirrors, daemon);
            let held: Vec<TabId> = window.composition.tabs().map(|tab| tab.id.clone()).collect();
            window.composition.reconcile(daemon, mirror);
            // A hidden tab has left the window too, and has no place to go back to.
            let gone =
                |tab: &&TabId| window.composition.tab(tab).is_none() && mirror.tab(tab).is_none();
            for tab in held.iter().filter(gone) {
                if let Some(place) = window::ClosedTabPlace::among(&held, tab) {
                    window.removed_tab_places.insert(tab.clone(), place);
                }
            }
            if let Some(mut left) = leaving {
                left.fell_to = window.keyboard();
                window.leaving = Some(left);
            }
            if window.composition.showing().is_none()
                && held.iter().any(|tab| mirror.tab(tab).is_some_and(|tab| tab.hidden))
            {
                window.hiding = true;
            }
        }
        let Some(mirror) = mirrors.remove(daemon) else { return };
        drop(mirrors);
        if let Some(inputs) = self.canvas_inputs.get_mut(daemon) {
            inputs.retain(|pane, _| mirror.pane(pane).is_some());
        }
        let attached = self.panes.entry(daemon.clone()).or_default();
        attached.retain(|pane, _| {
            let held = mirror.pane(pane);
            if held.is_some_and(|held| {
                !held.quick_terminal && mirror.tab(&held.tab).is_some_and(|tab| tab.hidden)
            }) {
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
    /// Bind channels for the terminals this publish will draw. Parked panes keep their channels.
    fn open_channels(&mut self, view: &mut zeno_core::composition::View) {
        let mut open = |daemon: &DaemonId, pane: &mut zeno_core::composition::ViewPane| {
            if pane.canvas.is_some()
                || pane.conversation.is_some()
                || pane.link_socket_path.is_some()
            {
                return;
            }
            if let Err(refusal) = self.open_channel(daemon, &pane.id) {
                log::error(
                    "pane.channel.unavailable",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "pane" => pane.id.to_string(),
                        "detail" => refusal,
                        "impact" => "this pane renders and ignores the keyboard",
                    },
                );
            }
            pane.link_socket_path =
                self.channel(daemon, &pane.id).map(|held| held.link_path().to_string());
        };
        if let Some(tree) = &mut view.tree {
            tree.visit_panes_mut(&mut open);
        }
        let floats = view.floating.iter_mut().chain(&mut view.window_floating);
        for float in floats.filter(|float| !float.minimized) {
            if let Some(pane) = &mut float.pane {
                open(&float.key.daemon, pane);
            }
        }
    }

    /// Binds a pane's socket and builds its input path.
    ///
    /// The socket is bound before this returns, and so before the shell is told about the
    /// pane it belongs to - which is what stops a bridge losing a race against its own
    /// listener.
    fn open_channel(&mut self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        self.require_grid(daemon, pane)?;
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
        let mirror = Arc::clone(&backend.mirror);
        let path = self.next_socket_path();
        let attached = PaneKey::new(daemon, pane);
        let stopped = attached.clone();
        let painting = attached.clone();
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

        let held = Arc::clone(&KEYS_HELD_FOR_TYPES);
        let input = PaneInput::new(pane.clone(), sink, &pane_input(), held);
        poison::lock(&mirror, "mirror").keep_type_keys(pane, input.type_keys());
        self.panes
            .entry(daemon.clone())
            .or_default()
            .insert(pane.clone(), Arc::new(AttachedPane { input, link: Arc::new(link) }));
        // The socket is bound and the shell has not been told about it yet, so this is the
        // earliest moment the wait for a bridge can be said to have started.
        watchdog::opened(PaneKey::new(daemon, pane));
        Ok(())
    }

    /// The path of a canvas's keys to its type. None for a pane that is no canvas.
    fn canvas_input(&mut self, daemon: &DaemonId, pane: &PaneId) -> Option<Arc<PaneInput>> {
        let backend = self.backends.get(daemon)?;
        let mut mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane)?.kind.canvas()?;
        let inputs = self.canvas_inputs.entry(daemon.clone()).or_default();
        let input = inputs.entry(pane.clone()).or_insert_with(|| {
            let (sink, held) = (Arc::clone(&backend.input), Arc::clone(&KEYS_HELD_FOR_TYPES));
            let input = PaneInput::new(pane.clone(), sink, &pane_input(), held).without_program();
            mirror.keep_type_keys(pane, input.type_keys());
            Arc::new(input)
        });
        Some(Arc::clone(input))
    }

    fn channel(&self, daemon: &DaemonId, pane: &PaneId) -> Option<&Arc<AttachedPane>> {
        self.panes.get(daemon)?.get(pane)
    }

    fn require_terminal(&self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        self.require(daemon, pane, zeno_core::mirror::Pane::require_terminal)
    }

    /// Refuses a pane that has no agent state to wait for.
    fn require_state(&self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        self.require(daemon, pane, zeno_core::mirror::Pane::require_state)
    }

    /// Refuses a pane the window does not draw with a terminal surface.
    fn require_grid(&self, daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
        self.require(daemon, pane, zeno_core::mirror::Pane::require_grid)
    }

    /// Asks `of` a pane's record, and passes a pane no mirror holds yet.
    fn require(
        &self,
        daemon: &DaemonId,
        pane: &PaneId,
        of: impl Fn(&zeno_core::mirror::Pane) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(backend) = self.backends.get(daemon) else { return Ok(()) };
        poison::lock(&backend.mirror, "mirror").pane(pane).map_or(Ok(()), of)
    }

    /// Every followed daemon's mirror, locked in the map's own order - the order that makes
    /// holding several at once safe (`view`).
    fn mirrors(&self) -> BTreeMap<&DaemonId, MutexGuard<'_, Mirror>> {
        self.backends
            .iter()
            .map(|(id, backend)| (id, poison::lock(&backend.mirror, "mirror")))
            .collect()
    }

    fn daemon_socket(&self, daemon: &DaemonId) -> Option<String> {
        Some(self.backends.get(daemon)?.socket_path.clone())
    }

    fn remote(&self, daemon: &DaemonId) -> bool {
        self.backends.get(daemon).is_some_and(|backend| backend.remote_host.is_some())
    }

    /// The pane this window's keyboard feeds.
    ///
    /// Handed back behind an `Arc` so the caller can let go of this lock before it sends
    /// anything. A send can be a round trip to a daemon, and holding the session across one
    /// would stall every event arriving from every other daemon behind a wedged one.
    fn keyboard_pane(&self, window: WindowId) -> Option<Arc<AttachedPane>> {
        let key = self.keyboard_key(window)?;
        self.panes.get(&key.daemon)?.get(&key.pane).map(Arc::clone)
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
        let tab = self.pane_tab(daemon, pane)?;
        self.windows[window].composition.region_of(daemon, &tab)
    }

    fn pane_tab(&self, daemon: &DaemonId, pane: &PaneId) -> Option<TabId> {
        let backend = self.backends.get(daemon)?;
        let held = poison::lock(&backend.mirror, "mirror");
        Some(held.pane(pane)?.tab.clone())
    }

    /// Whether no request has moved the keyboard by hand since `since`, the count read at a
    /// press. True with nothing to compare.
    fn keyboard_unmoved_since(&self, since: Option<u64>) -> bool {
        since.is_none_or(|since| self.keyboard_moves_by_hand == since)
    }

    /// Where a window's keyboard is, as the pane it feeds.
    fn keyboard_key(&self, window: WindowId) -> Option<PaneKey> {
        self.windows[window].keyboard()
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
                                    different mint, or two Zenos writing one",
                    },
                );
                break;
            }
            found = Some((id.clone(), held.tab.clone()));
        }
        found
    }

    /// Why no machine holds a pane somebody named, so `cost`: it closed, if any machine remembers
    /// closing it. Otherwise a machine this window cannot hear from, or one still restoring, may
    /// hold it all the same, and the window lets go of a daemon's panes while it restarts.
    fn why_no_pane(&self, pane: &PaneId, cost: &str) -> String {
        let mut unconnected: Vec<String> = poison::lock(&ATTACHES, "attaches")
            .under_way
            .iter()
            .filter(|daemon| !self.backends.contains_key(*daemon))
            .map(ToString::to_string)
            .collect();
        let mirrors = self.mirrors();
        let now_ms = now_ms();
        let has_closed = mirrors
            .values()
            .flat_map(|mirror| mirror.closed(now_ms))
            .any(|closed| closed.id == *pane || closed.callsign == pane.as_str());
        if has_closed {
            return format!(
                "{pane} has closed, so {cost}. `zeno pane reopen {pane}` brings it back."
            );
        }
        let mut restoring = Vec::new();
        for (daemon, mirror) in mirrors {
            if mirror.health() != Health::Connected {
                unconnected.push(daemon.to_string());
            } else if mirror.restoring() {
                restoring.push(daemon.to_string());
            }
        }
        if unconnected.is_empty() && restoring.is_empty() {
            return format!(
                "no daemon this window is following holds a pane called {pane}, so {cost}. Either \
                 it closed while this was in flight, or the name came from an older window - \
                 `zeno window` lists the panes this one has."
            );
        }
        let reconnects = if unconnected.is_empty() { "" } else { " Zeno reconnects on its own." };
        let mut may_hold_it = Vec::new();
        for (daemons, state) in
            [(unconnected, "not connected"), (restoring, "still bringing panes back")]
        {
            if !daemons.is_empty() {
                let are = if daemons.len() == 1 { "is" } else { "are" };
                may_hold_it
                    .push(format!("{} {are} {state} and may hold it.", daemons.join(" and ")));
            }
        }
        let may_hold_it = may_hold_it.join(" ");
        format!(
            "no daemon that answers holds a pane called {pane}, so {cost}. \
             {may_hold_it}{reconnects} `zeno window` lists the panes there are."
        )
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
        self.windows[window].float_keyboard = None;
        if let Some((_, tab)) = self.locate(pane) {
            self.windows[window].presentation.folded_tabs.remove(&tab);
        }
        Ok(())
    }

    /// Whether a window's keyboard can go to a pane by itself: a daemon here still holds the pane,
    /// it is visible in its tab, and no other window holds the tab, as this process last heard.
    fn reachable(&self, window: WindowId, pane: &PaneKey) -> bool {
        if let Some(over) = self.window_floating(pane) {
            return over == window
                && self.windows[window].window_float(pane).is_some_and(|float| !float.minimized);
        }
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

    /// Whether somebody in `window` can be acting on a pane: one the window can go to, or the quick
    /// terminal while it is on screen, whose panel belongs to no window.
    fn can_act_on(&self, window: WindowId, pane: &PaneKey) -> bool {
        self.quick_terminal.showing() == Some(pane) || self.reachable(window, pane)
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
        let name = format!("zeno-{}-{}.sock", std::process::id(), self.next_socket);
        self.next_socket += 1;
        std::env::temp_dir().join(name).to_string_lossy().into_owned()
    }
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

/// Why a pane could not be attached.
pub(crate) enum AttachError {
    Unreachable(String),
    NoSuchPane { pane: String, held: usize, dropped: usize },
    NoChannel(String),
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
/// joined here. Every daemon already being followed is asked; a Zeno with no config has one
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
        wait_for_attaches(patience(FIRST_SNAPSHOT));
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

/// Applies what a daemon just said to what Zeno is holding open.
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
    // daemon with nothing on screen keep arriving: a tab Zeno asked for a moment ago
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

/// The way to one daemon, or why there is not one.
fn channel(daemon: &DaemonId) -> Result<Arc<dyn BackendChannel>, String> {
    poison::lock(&SESSION, "session").channel_of(daemon).ok_or_else(|| {
        format!(
            "the daemon {daemon} is in this window's composition and is not being followed, \
                 which is a bug in the core rather than a state to recover from"
        )
    })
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
        // launch reopens (mip/0006-one-process.md, section 4; Fencil: quitting-is-not-closing).
        // Ending the sessions is the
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
        save_all(&mut session);
    }
    arrangements::drain();
    workspace_sync::flush();
    telemetry::flush();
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
/// A stop request rather than a signal, because a signal is not available: Zeno puts a daemon
/// it starts in a session of its own so that quitting cannot take the agents with it, and a
/// daemon on another machine has no pid here at all. The socket is the only handle, and it is
/// the better one - it gives a pane's process a catchable SIGHUP and a moment to act in rather
/// than a SIGKILL (kan a_28YghIUw2).
///
/// A longer timeout than an ordinary request. This is a daemon tearing down every pane it
/// holds, and the alternative to waiting is reporting a failure for a stop that worked.
///
/// A daemon that will not answer is reported and left. It is still running, its agents are
/// still going, and the honest thing is to say which one rather than to insist - `zeno
/// window` names every daemon and its socket, which is what makes ending one by hand safe.
fn close_daemons(daemons: &[(DaemonId, String)], coordinator: Option<&Path>) {
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
    let (mut stopped, mut refused) = (0usize, Vec::new());
    for (daemon, socket_path) in daemons {
        let result = match coordinator {
            Some(coordinator) => machine_links::stop(coordinator, daemon, socket_path),
            None => launch::stop(socket_path.as_ref(), patience(PATIENCE)),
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
                        "check" => "whether that daemon is answering at all - `zeno daemons` \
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
