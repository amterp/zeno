//! One test's turn with the seam.
//!
//! There is one session per process, holding every window the process shows, so the seam keeps it
//! in a global - which is the honest expression of the arrangement and was also, for a while, a
//! rule about tests: a test binary is a process too, so a second test in one could not have a
//! session of its own. Every
//! file under `tests/` held exactly one `#[test]`, and adding a gesture cost a new file and a
//! new daemon.
//!
//! What that actually cost was bisectability rather than coverage. A file that could hold one
//! test held one *scenario* instead - `attach.rs` chained nine through helper functions - and a
//! chained scenario stops at the first failure, so the later behaviour never runs and one red
//! run cannot say whether that broke too.
//!
//! This is the way out: a lock so the tests in a binary take their turns, and a reset so each
//! turn starts where a fresh process would. The gate runs each of them in a process of its own
//! besides (`tools/run-tests.py`), so there the lock is never contended; under `cargo test` it
//! is what keeps them apart.
//!
//! Not behind a feature flag. A flag would have to be turned on by the test targets of this
//! crate, which is every caller there will ever be, and the shipped dylib exports what
//! `include/zeno.h` declares rather than everything this crate happens to make public.

use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use zeno_core::composition::DaemonId;
use zeno_core::mirror::backend::PaneId;

use crate::proto::Response;
use crate::proto::response::Payload;
use crate::{session, watchdog};

/// Which test is using the seam. Held for the length of one, so the tests in a binary run one
/// at a time rather than racing each other through one session.
static TURN: Mutex<()> = Mutex::new(());

/// Set once per process, before the first test's session reads anything.
static SCRATCH_HOME: Once = Once::new();

/// Points `ZENO_HOME` at a directory of this process's own unless the test binary chose one.
///
/// Without it a test's window reads and writes the home of whoever runs the suite: a config with
/// a `[[schedule]]` block left its source id in `~/.zeno/state`, and from then on a launch with
/// no config file sent schedules where the next test expected none.
fn use_a_scratch_home() {
    if std::env::var_os("ZENO_HOME").is_some() {
        return;
    }
    let home = std::env::temp_dir().join(format!("zeno-test/seam-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("a scratch Zeno home can be made");
    // SAFETY: the caller holds `TURN`, and this runs before the first session of the process
    // exists, so no thread of the seam's is reading the environment.
    unsafe { std::env::set_var("ZENO_HOME", &home) };
}

/// How long the window gives a daemon or the shell to answer in a test, where a person gets ten
/// seconds or so. They are waiting; a test is not, and on a busy machine an answer late by the
/// product's limit was a failure of the test rather than of Zeno. As long as
/// `zeno_harness::PATIENCE`, which every other wait in the suite has.
const PATIENCE: Duration = Duration::from_mins(1);

/// Has the window give up on a daemon's answer as soon as it does for a person, until the next
/// [`fresh_session`]: for a test of what it does then, which would otherwise wait out a minute.
/// A window's connection to a daemon keeps the limit it opened with, so a test about anything but
/// the person's messages calls this before the window starts.
pub fn use_product_patience() {
    session::patience::set(None);
}

/// Holds the canvas bridge's rate-limit clock until the next session reset.
pub fn hold_canvas_rate_time(now: Instant) {
    session::canvas_bridge::hold_rate_time_for_test(now);
}

/// Waits for snapshots already queued for disk by the arrangement writer.
pub fn flush_arrangements() {
    session::arrangements::drain();
}

/// A session nobody else has touched, for the length of this test.
///
/// Take it as the first line of a `#[test]` and keep the guard alive for the whole of it:
///
/// ```ignore
/// #[test]
/// fn a_pane_can_be_typed_into() {
///     let _turn = zeno::testing::fresh_session();
///     let daemon = Daemon::start();
///     ...
/// }
/// ```
///
/// The reset happens on the way in rather than on the way out, which is what makes a test that
/// panics cost only itself: whatever it left behind is cleared by whoever goes next, and there
/// is no teardown for a panic to skip. A poisoned lock is recovered for the same reason the
/// rest of the seam recovers its own - the next test should fail on its own assertions, not on
/// the last one's ghost.
///
/// The environment is not reset, and cannot be: it belongs to the process, which every test in
/// a binary shares. `ZENO_HOME` is the exception: it is given a scratch directory once, unless
/// the binary set its own before its first session. The settings it is read for once per process - the typeable and painting
/// deadlines - are set here instead, and go back to the environment's on every reset. A file a test writes is its own business; every helper here
/// already puts one under the daemon's scratch root.
#[must_use]
pub fn fresh_session() -> Turn {
    let turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    SCRATCH_HOME.call_once(use_a_scratch_home);
    session::reset();
    session::patience::set(Some(PATIENCE));
    crate::handler::reset_open_url_rate_limit();
    Turn { _turn: turn }
}

/// How long starting waits for the daemons a config names before the window opens without the
/// ones still on their way, in place of one second, until the next reset.
pub fn set_startup_grace(grace: Duration) {
    session::attaching::set_startup_grace(grace);
}

/// The pane input settings the window is running - `option_as_alt` and the `[text]` chords - which
/// no request reads back, since a shell never needs them: they act inside each pane's input.
pub fn pane_input() -> zeno_core::input::PaneInputSettings {
    session::startup::pane_input()
}

/// What every daemon reached from now on is told about this window's settings, if anything.
pub fn daemon_settings() -> Option<zeno_core::daemon_settings::DaemonSettings> {
    session::daemon_settings()
}

/// The last messaging invalidation observed from this daemon, and the last partner pass finished.
pub fn partner_refresh_progress(daemon: &str) -> (u64, u64) {
    session::partner_refresh_progress(daemon)
}

/// The last group notice observed by the partner worker's invalidation path.
pub fn partner_notice_progress(daemon: &str, group: &str) -> u64 {
    session::partner_notice_progress(daemon, group)
}

/// Sets how long a window's frame goes unchanged before the workstation's daemon is told it,
/// which is long enough by default that a test would wait on it.
pub fn set_workspace_frame_settle(after: Duration) {
    session::set_frame_settle(Some(after));
}

/// How long a pane may go without its bridge dialing in before it is reported untypeable, in
/// place of `ZENO_TYPEABLE_DEADLINE_MS`, until the next reset. Zero switches the watch off.
pub fn set_typeable_deadline(deadline: Duration) {
    watchdog::set_typeable_deadline(deadline);
}

/// How long a pane asked for a frame may go without one before it is reported, in place of
/// `ZENO_PAINTING_DEADLINE_MS`, until the next reset. Zero switches the watch off.
pub fn set_painting_deadline(deadline: Duration) {
    watchdog::set_painting_deadline(deadline);
}

/// Has the window treat `daemon` as speaking a protocol from before spanning trees (MIP-8, Fencil:
/// spanning-tab-replicated-tree-with-foreign-leaves), so it
/// never writes one a tab's whole tree, until the next reset. The suite runs only daemons built
/// from this commit, and this is how it reaches the arrangement a tab keeps when its machines
/// are all older.
pub fn treat_as_before_spanning(daemon: &str) {
    session::treat_as_before_spanning(daemon);
}

/// Has the window treat its next write of a tab's whole tree to `daemon` as refused, as a part
/// that moved on or stopped answering in between refuses one, until it is spent or the next reset.
pub fn refuse_next_tree_write_to(daemon: &str) {
    session::refuse_next_tree_write_to(daemon);
}

/// Has the window's next change to a tab spanning machines - a rearrangement, or a pane made or
/// moved into it - read every part's copy one generation behind what it holds, as a window does
/// when a newer write lands between reading the copies and writing the change. The parts then
/// refuse the change as worked out from an older tree, which is how a test reaches what the window
/// does about that without racing for it. Called twice, the read after that one is stale too, as
/// when a second write lands before the window has asked again.
pub fn read_next_spanning_write_stale() {
    session::read_next_spanning_write_stale();
}

/// Whether this window's record of `daemon` holds `pane` open as reopened after close
/// `reopened_after`. What the window knows, which runs ahead of what it has acted on.
pub fn is_open_as(daemon: &str, pane: &str, reopened_after: Option<u64>) -> bool {
    session::is_open_as(&DaemonId::new(daemon), &PaneId::new(pane), reopened_after)
}

/// Has an attached pane's type take `chords`, as though its daemon had said so, until the daemon
/// next says something of the pane. For measuring what declared keys cost where no plugin runs.
///
/// # Panics
///
/// When the pane is not attached.
pub fn declare_type_keys(daemon: &str, pane: &str, chords: &[String]) {
    session::attached_pane(&DaemonId::new(daemon), &PaneId::new(pane))
        .expect("the pane is attached")
        .input
        .set_type_keys(chords);
}

/// Input queued until an image or file paste releases it.
pub fn image_queued_inputs(daemon: &str, pane: &str) -> usize {
    session::image_queued_inputs(&DaemonId::new(daemon), &PaneId::new(pane))
}

/// How many callers are watching agent states right now.
///
/// For a test proving that a caller who hangs up is let go. Nothing else reads it: a watch whose
/// caller has gone costs a thread, and nothing a caller can observe says whether it was kept.
pub fn watchers() -> usize {
    crate::watch::count()
}

/// Starts Zeno with this config and opens its first window.
#[cfg(test)]
pub(crate) fn open_window(config: &std::path::Path) {
    use prost::Message;

    use crate::proto::{OpenWindow, Startup, request};

    for payload in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        let reply = crate::dispatch(&crate::proto::Request::new(payload).encode_to_vec());
        assert_ok(&Response::decode(reply.as_slice()).expect("the seam answers"));
    }
}

/// Fails the test unless the core did what it was asked. Some requests are answered with what came
/// of them rather than a bare `Ok`: a pane made or opened, the draft saved, the key handled. A
/// request whose fate the core does not know, `Unanswered`, was not done.
#[track_caller]
pub fn assert_ok(response: &Response) {
    match &response.payload {
        Some(
            Payload::Ok(_)
            | Payload::Made(_)
            | Payload::Opened(_)
            | Payload::Draft(_)
            | Payload::KeyHandled(_),
        ) => {}
        other => panic!("expected the core to do this, and it answered {other:?}"),
    }
}

/// One test's turn, given up when it is dropped.
#[derive(Debug)]
pub struct Turn {
    _turn: MutexGuard<'static, ()>,
}

impl Turn {
    /// Quits this window and opens another one, inside the same test.
    ///
    /// The reset `fresh_session` does, without taking the turn again - the lock is not
    /// reentrant, so a test that called `fresh_session` twice would hang rather than
    /// relaunch.
    ///
    /// What it buys is the one behaviour a single launch structurally cannot show: what a
    /// window does with the arrangement the launch before it wrote down. A file on disk is
    /// all that carries between the two, which is exactly what carries between two
    /// processes, so a test that relaunches is testing the same seam a second process would
    /// come through.
    ///
    /// The event callback goes with everything else, so a caller that was watching events
    /// has to set it again before driving the second launch.
    pub fn relaunch(&self) {
        session::reset();
    }
}

/// What the window told daemons about their overlays, in order, once
/// [`record_overlay_traffic`] has been called.
#[derive(Debug, Default)]
pub struct OverlayTraffic {
    /// Each report, with the daemon it went to.
    pub reports: Vec<(String, zeno_daemon_proto::ReportOverlay)>,
    /// Each daemon asked to send its overlays again.
    pub follows: Vec<String>,
}

static OVERLAY_TRAFFIC: Mutex<OverlayTraffic> =
    Mutex::new(OverlayTraffic { reports: Vec::new(), follows: Vec::new() });

#[derive(Debug)]
struct Recorder;

impl session::overlays::DaemonOverlays for Recorder {
    fn follow(&self, daemon: &DaemonId, _foreground: bool) {
        lock_traffic().follows.push(daemon.to_string());
    }

    fn report(
        &self,
        daemon: &DaemonId,
        report: zeno_daemon_proto::ReportOverlay,
        _origin: Option<session::overlays::ReportOrigin>,
    ) {
        lock_traffic().reports.push((daemon.to_string(), report));
    }
}

fn lock_traffic() -> MutexGuard<'static, OverlayTraffic> {
    OVERLAY_TRAFFIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Sends what the window tells daemons about overlays to a record the test reads with
/// [`overlay_traffic`], in place of the daemons, whose own overlay streams the window then no
/// longer hears: the test hands it each message with [`overlay_stream`].
pub fn record_overlay_traffic() {
    *lock_traffic() = OverlayTraffic::default();
    session::overlays::connect(std::sync::Arc::new(Recorder));
    session::daemon_overlays::stand_in_for_daemons();
}

/// Delivers an asynchronous button refusal from `daemon`'s `instance` back to `window`, as
/// `daemon_overlays::settle_button` does when the daemon refuses a reported press.
pub fn overlay_button_refused(
    window: &str,
    daemon: &str,
    instance: u64,
    generation: u64,
    button: &str,
    reason: &str,
) {
    session::overlays::button_refused(
        window,
        &zeno_core::overlay::CardId { daemon: daemon.to_string(), instance, generation },
        button,
        reason.to_string(),
    );
}

/// Takes what the window has told daemons about overlays since the last call.
pub fn overlay_traffic() -> OverlayTraffic {
    std::mem::take(&mut *lock_traffic())
}

/// Hands the window one message of `daemon`'s overlay stream, as following it would.
pub fn overlay_stream(daemon: &str, instance: u64, stream: zeno_daemon_proto::OverlayStream) {
    session::overlays::received(&DaemonId::new(daemon), instance, stream, &|| true);
}

/// `daemon` said its identity is `identity`, as it does before its overlays are followed.
pub fn overlay_identity(daemon: &str, identity: &str) {
    session::overlays::bound(&DaemonId::new(daemon), identity.to_string());
}

/// `daemon` stopped answering, as far as its overlays go.
pub fn overlays_detached(daemon: &str) {
    session::overlays::detached(&DaemonId::new(daemon));
}
