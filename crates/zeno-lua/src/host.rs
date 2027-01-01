//! What the runtime asks of whatever it runs inside, a daemon or a test, and the values that
//! cross that line (`docs/lua-plugins.md`, section 4.2; `docs/contracts.md`, sections 4, 5.2, 5.3
//! and 5.4).

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeno_verbs::{
    Detail, Ending, EpisodeFacts, Expect, Field, PaneFacts, Reason, Scalar, Unless, Verb, asked,
};

use crate::crew::StateId;
use crate::forward::ForwardChange;
use crate::group_change::GroupChange;
use crate::prompt::Prompt;
use crate::store::{StoreError, Stored};
use zeno_api::pane_request::Request as PaneTypeAsked;
use zeno_core::file_ref::FileRef;
use zeno_core::overlay::{Draft, Owner, Rejection, RejectionCode};
use zeno_rows::ListSource;

pub type Json = serde_json::Value;
pub type JsonMap = serde_json::Map<String, Json>;

pub use crate::host_io::*;
pub use crate::identity::PluginIdentity;
pub use zeno_core::canvas::{CanvasDocument, CanvasDocumentKind, CanvasImageType};
pub use zeno_core::plugin_manifest::PluginId;
use zeno_core::plugin_prompt::PluginReply;

fn overlays_unavailable() -> Rejection {
    Rejection::new(RejectionCode::Unsupported, "this host does not serve overlays")
}

/// What came of a question a pane's code asked the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneAnswer {
    /// What the person said, which may not be an answer the question allows.
    Given(PluginReply),
    /// They dismissed it, or the window it was in has gone.
    Nothing,
    /// No window shows the pane, or none that shows it can ask.
    NoWindow,
}

pub type PaneAnswered = Box<dyn FnOnce(PaneAnswer) + Send>;

/// Everything the runtime asks of whatever it runs inside: a daemon, or a test.
///
/// Methods return at once except for bounded file operations. None calls back into the runtime.
pub trait Host: Send + Sync {
    /// The panes, groups and machines as they stand, asked for at most once per handler, when it
    /// first reads. Handlers that read before anything changes may be given the same copy.
    fn world(&self) -> Arc<World>;

    /// Fills in what changes with every moment, and so is in no copy of the workspace: how long
    /// ago each pane in `holdings` last drew.
    fn time_holdings(&self, _holdings: &mut [Holding]) {}
    /// Settings above the root for the placement carried by a linked pane observation.
    fn linked_pane_settings(
        &self,
        _placement: &PanePlacement,
    ) -> Option<BTreeMap<String, JsonMap>> {
        None
    }
    /// Calls a verb under an operation's name, which belongs to this plugin alone, and returns
    /// at once with how the call stands (`docs/contracts.md`, sections 4.4 and 5.4). A try it
    /// begins ends once, as an `intent.ended` observation carrying its submission. A call while
    /// a try is in flight, or after the operation acted or may have, begins none.
    fn call(&self, plugin: &PluginIdentity, operation: &str, intent: Intent) -> Called;
    /// Whether `pane` is one that a call of [`Intent::New`] named and that is not in the world
    /// yet: it is being made, or was made just now.
    fn is_opening(&self, _pane: &str) -> bool {
        false
    }
    /// Takes back what the operation has queued and not typed. It has no ending of its own: the
    /// try it was aimed at ends once, as it really ended.
    fn cancel(&self, plugin: &PluginIdentity, operation: &str);
    /// How the binding under an operation's name stands, read without submitting anything. None
    /// when the name is bound to nothing.
    fn read(&self, plugin: &PluginIdentity, operation: &str) -> Option<Bound>;
    /// Ends the plugin's use of a name: a cancel, as above, and the name is free at once, so the
    /// next call under it begins a new use. Returns once the name is free.
    fn forget(&self, plugin: &PluginIdentity, operation: &str);
    /// A page of a terminal pane's text, or the rows where a search matches. The reason is
    /// `no_pane` for a pane nobody knows, `invalid` for one with no terminal, `cannot` for a turn
    /// when none has started or a search with too many matches, and `unreachable` or
    /// `peer_too_old` for a pane on another machine.
    fn read_pane(&self, _asked: &zeno_api::ReadPane) -> Result<PaneRead, Reason> {
        Err(Reason::NoPane)
    }
    /// What the type of a pane declares, its fields, or items of a list in it, as the JSON of the
    /// API's answer to `asked`. The reason is `no_pane` for a pane nobody knows, `unreachable` or
    /// `peer_too_old` for one on another machine, `invalid` for a field or a list it does not have,
    /// and `cannot` for a list that cannot be read.
    fn read_pane_type(&self, _asked: &PaneTypeAsked) -> Result<Json, Reason> {
        Err(Reason::NoPane)
    }
    /// The same when this daemon holds the answer, and None when it may have to wait for a disk or
    /// for another machine.
    fn read_pane_type_at_once(&self, asked: &PaneTypeAsked) -> Option<Result<Json, Reason>> {
        Some(self.read_pane_type(asked))
    }
    /// Has what is pressed in these panes, whose code makes way for what their plugin loads next,
    /// wait for the code that is started then.
    fn pause_panes(&self, _panes: &[String]) {}
    /// Runs a method in a pane that follows another, and tells nobody how it ended. A newer call for
    /// the pane replaces one that has not begun. The reason is why it was dropped at once, which is
    /// also so once `is_current` says that the code that calls has ended.
    fn call_latest(&self, _call: LatestCall, _is_current: &dyn Fn() -> bool) -> Result<(), Reason> {
        Err(Reason::NoPane)
    }
    /// A page of a group's log, in this daemon's names. The reason is `no_group` for a group
    /// nobody knows, and `unreachable` or `peer_too_old` for one kept on another machine.
    fn history(&self, _asked: &HistoryAsked) -> Result<zeno_api::Page, Reason> {
        Err(Reason::NoGroup)
    }
    /// The SSH forwards of `machine`, or of every machine. The reason is `unsupported` for a daemon
    /// that holds no SSH links.
    fn forwards(&self, _machine: Option<&str>) -> Result<Vec<zeno_api::Forward>, Reason> {
        Err(Reason::Unsupported)
    }
    /// A canvas's document as it was last written, for a pane this host runs. The reason is
    /// `no_pane` for a pane nobody knows, `cannot` for one that holds no canvas or whose
    /// document could not be read, and `unreachable` for a canvas on another machine.
    fn read_canvas(&self, _pane: &str) -> Result<CanvasRead, Reason> {
        Err(Reason::NoPane)
    }
    /// A PNG of a canvas's page as the window drawing it shows it, or of the whole page. `no_pane` for a pane this
    /// daemon does not run, `invalid` for one that is not a canvas, `needs_window` with no Zeno
    /// window to take it, and `cannot` or `no_answer` when the window could not.
    fn screenshot_canvas(&self, _pane: &str, _full_page: bool) -> Result<CanvasScreenshot, Reason> {
        Err(Reason::NeedsWindow)
    }
    /// Scrolls a canvas's page, as [`zeno_core::canvas::CanvasScroll::parse`] reads `to` and
    /// `by_pages`. `cannot` when the window did not, a selector that matched nothing included,
    /// and otherwise the reasons a picture of it gets.
    fn scroll_canvas(
        &self,
        _pane: &str,
        _to: &str,
        _by_pages: Option<f64>,
    ) -> Result<CanvasScrolled, Reason> {
        Err(Reason::NeedsWindow)
    }
    /// A PNG of a whole window. `no_window` for one that does not exist or is closed,
    /// `needs_window` with no Zeno app to take it, and `cannot` or `no_answer` when the app could
    /// not.
    fn screenshot_window(&self, _window: &str) -> Result<WindowScreenshot, Reason> {
        Err(Reason::NeedsWindow)
    }
    /// Moves the page of a URL canvas, once an attached window has been told to.
    fn navigate_canvas(&self, _pane: &str, _step: CanvasMove) -> Result<(), Reason> {
        Err(Reason::NeedsWindow)
    }
    /// Opens a URL in the person's browser, for `plugin`.
    fn open_url(&self, _plugin: &PluginIdentity, _url: &str) -> Result<(), Reason> {
        Err(Reason::NeedsWindow)
    }
    /// Queues an ephemeral event for an HTML canvas, without binding an operation.
    fn emit_canvas(&self, _pane: &str, _name: String, _data_json: String) -> Result<(), Reason> {
        Err(Reason::NoPane)
    }
    /// Gives `heir` every operation kept under its name alone, as [`PluginStore::adopt`] gives it
    /// the stored state.
    fn adopt(&self, heir: &PluginIdentity);
    /// Asks the person at the window that shows `pane`. `answered` is called once, on a thread
    /// that holds no lock, unless the question is withdrawn, and then it is dropped.
    ///
    /// Nobody is asked once `is_current` says that the code that asks is not the pane's any more. The
    /// daemon withdraws what a pane's code asked when it starts the next. Code may have been told
    /// [`Told::Closing`](crate::pane_code::Told::Closing) long before that, so it withdraws what it
    /// asked when it finds itself closed.
    fn ask_in_pane(
        &self,
        _pane: &str,
        _prompt: Prompt,
        answered: PaneAnswered,
        _is_current: &dyn Fn() -> bool,
    ) {
        answered(PaneAnswer::NoWindow);
    }
    /// Takes back a question of [`Host::ask_in_pane`]. A number that names none is passed over.
    fn withdraw_question(&self, _id: u64) {}
    fn begin_overlays(&self, _owner: &Owner) {}
    fn retire_overlays(&self, _owner: &Owner) {}
    /// Publishes an overlay. `by_person` says the plugin is answering something the person at a
    /// window just did, the only case a spotlight is kept (`overlay::granted_emphasis`).
    fn put_overlay(
        &self,
        _owner: &Owner,
        _workstation: bool,
        _key: &str,
        _draft: Draft,
        _by_person: bool,
    ) -> Result<(u64, String), Rejection> {
        Err(overlays_unavailable())
    }
    fn remove_overlay(&self, _owner: &Owner, _key: &str) {}
    fn respond_overlay(
        &self,
        _workstation: bool,
        _handle: &str,
        _generation: u64,
        _button: &str,
    ) -> Result<(), Rejection> {
        Err(overlays_unavailable())
    }
    fn acknowledge_overlay(
        &self,
        _owner: &Owner,
        _generation: u64,
        _submission: &str,
        _refusal: Option<String>,
    ) {
    }

    /// Every answer the person has given to a tracked post from `plugin`.
    fn banner_answers(&self, _plugin: &PluginIdentity) -> Vec<BannerAnswer> {
        Vec::new()
    }
    /// Asks every linked machine for the answers to tracked posts from this daemon. Each machine
    /// returns its answers later through
    /// [`crate::Runtime::banner_answers_from`].
    fn ask_linked_banner_answers(&self) {}
    /// Queues a record, an event, a decoration or a tag and returns at once. Returns the cap it broke,
    /// if it broke one.
    /// `cause` is the request that started the run which publishes, where one did.
    fn publish(
        &self,
        plugin: &PluginId,
        publication: Publication,
        cause: Option<&Cause>,
    ) -> Result<(), Refused>;
    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish(plugin, record, None)
    }
    fn remove_plugin_records(&self, _plugin: &PluginId) {}
    fn set_plugin_order(&self, _plugins: &[PluginId]) {}
    /// Shows or hides what `plugin` records about a pane, as the pane opens, closes or is
    /// forgotten.
    fn pane_records(&self, _plugin: &PluginId, _pane: &str, _state: RecordPane) {}
    fn reconcile_records(&self, _world: &World) {}

    fn exec(&self, _plugin: &PluginIdentity, _id: ExecId, _exec: Exec) -> Result<(), IoFailure> {
        Err(IoFailure::new("exec_unavailable"))
    }

    /// Cancels programs that run or wait, all of them before another starts in the place of one.
    fn cancel_execs(&self, _ids: &[ExecId]) {}

    fn spawn(
        &self,
        _plugin: &PluginIdentity,
        _id: ProcessId,
        _request: Spawn,
    ) -> Result<(), IoFailure> {
        Err(IoFailure::new("spawn_unavailable"))
    }

    fn stop_spawn(&self, _id: ProcessId, _reason: &'static str) {}

    /// What a process has produced since this was last asked. The host reads no more of a process
    /// than fits until its plugin has asked again.
    fn process_events(&self, _id: ProcessId) -> Vec<ProcessEvent> {
        Vec::new()
    }

    fn watch_pid(&self, _id: ProcessId, _request: PidWatch) -> Result<PidInfo, IoFailure> {
        Err(IoFailure::new("watch_unavailable"))
    }

    fn stop_watching_pid(&self, _id: ProcessId) {}

    /// Makes a call on a file for the state `asker`, beside the states. `done` is called once, on a
    /// thread that must not be kept. Dropping what is returned cancels the call, and then `done` is
    /// only dropped, once nothing works on the call any more.
    fn on_file(
        &self,
        _plugin: &PluginIdentity,
        _asker: StateId,
        call: FileCall,
        done: FileDone,
    ) -> Box<dyn Any + Send> {
        done(call.make_here(self));
        Box::new(())
    }

    /// How many cells text takes on the screen that shows a pane's rows.
    fn clusters(&self) -> zeno_rows::Clusters {
        zeno_rows::one_cell_each
    }

    /// Copies files and folders of any machines into a directory for the state `asker`, for as long
    /// as that takes. `done` is called once, on a thread that must not be kept. Dropping what is
    /// returned ends the copy.
    fn copy_files(
        &self,
        _plugin: &PluginIdentity,
        _asker: StateId,
        _files: Vec<FileRef>,
        _directory: FileRef,
        done: CopyDone,
    ) -> Box<dyn Any + Send> {
        let failure = Some(IoFailure::new("fs_unavailable"));
        done(FilesCopied { files: Vec::new(), failure });
        Box::new(())
    }

    /// Opens a list of files for the state `asker`, on the machine of `file`, and returns at once.
    /// `wake` is called when the list has something newer to show, on a thread that must not be
    /// kept, and never from inside a call of the list. The list ends with the state, or once
    /// nothing holds it.
    fn open_list(
        &self,
        _plugin: &PluginIdentity,
        _asker: StateId,
        _file: &FileRef,
        _of: FileList,
        _wake: Wake,
    ) -> Result<Arc<dyn ListSource>, IoFailure> {
        Err(IoFailure::new("fs_unavailable"))
    }

    /// Does `work`, which may wait for the app or for another machine, beside the states.
    fn beside(&self, work: Box<dyn FnOnce() + Send>) {
        work();
    }

    fn read_file(&self, _path: &str, _max_bytes: usize) -> Result<Vec<u8>, IoFailure> {
        Err(IoFailure::new("fs_unavailable"))
    }

    fn write_file(
        &self,
        _path: &str,
        _content: &[u8],
        _options: WriteFile,
    ) -> Result<(), IoFailure> {
        Err(IoFailure::new("fs_unavailable"))
    }

    fn stat_file(&self, _path: &str) -> Result<Option<FileStat>, IoFailure> {
        Err(IoFailure::new("fs_unavailable"))
    }
}

/// A request of the public API: on which connection, and its correlation id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cause {
    pub connection: u64,
    pub correlation: String,
}

pub trait Clock: Send + Sync {
    /// Wall time, in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
    /// Time since an arbitrary start that never goes backwards.
    fn monotonic(&self) -> Duration;
    /// The CPU time the calling thread has spent, which a handler's budget is measured in: time
    /// spent waiting on the machine is not the handler's to answer for.
    fn thread_cpu(&self) -> Duration {
        self.monotonic()
    }
    /// How far local time is ahead of UTC at a wall time, in seconds.
    fn utc_offset_s(&self, _at_ms: u64) -> i32 {
        0
    }
}

/// The machine's own clocks.
#[derive(Debug)]
pub struct SystemClock {
    started: std::time::Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock { started: std::time::Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        let since_epoch =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn thread_cpu(&self) -> Duration {
        let mut spec = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `spec` is plain data that `clock_gettime` fills in, and lives for the call.
        let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut spec) };
        if read != 0 {
            return self.monotonic();
        }
        Duration::new(
            u64::try_from(spec.tv_sec).unwrap_or(0),
            u32::try_from(spec.tv_nsec).unwrap_or(0),
        )
    }

    fn utc_offset_s(&self, at_ms: u64) -> i32 {
        system_utc_offset_s(at_ms)
    }
}

/// How far this machine's local time is ahead of UTC at a wall time, in seconds.
pub fn system_utc_offset_s(at_ms: u64) -> i32 {
    // The libc crate deprecates `time_t` on musl ahead of widening it there, and it is still
    // the type `localtime_r` takes on every target.
    #[allow(deprecated)]
    let seconds = libc::time_t::try_from(at_ms / 1000).unwrap_or(0);
    // SAFETY: `tm` is plain data that `localtime_r` fills in, and both pointers are to
    // values that live for the call. A null return leaves `tm` zeroed, which reads as UTC.
    let offset = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&raw const seconds, &raw mut tm);
        tm.tm_gmtoff
    };
    i32::try_from(offset).unwrap_or(0)
}

/// A clock a test moves by hand. Its readings move together, and nothing else moves them, but
/// [`FakeClock::wait`] moves the wall and monotonic readings without the CPU time.
#[derive(Debug)]
pub struct FakeClock {
    readings: Mutex<(u64, Duration, i32)>,
    /// Time [`FakeClock::wait`] passed, which no thread spent on the CPU.
    waited: Mutex<Duration>,
}

impl FakeClock {
    /// 2026-01-01T00:00:00Z, so a test's times are the same on every run.
    pub const START_MS: u64 = 1_767_225_600_000;

    pub fn new() -> FakeClock {
        FakeClock::starting_at(FakeClock::START_MS)
    }

    pub fn starting_at(now_ms: u64) -> FakeClock {
        FakeClock { readings: Mutex::new((now_ms, Duration::ZERO, 0)), waited: Mutex::default() }
    }

    pub fn advance(&self, by: Duration) {
        let mut readings = self.lock();
        readings.0 += u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        readings.1 += by;
    }

    /// Passes `by` as a thread waiting does: the wall and monotonic clocks move, and the CPU
    /// time does not.
    pub fn wait(&self, by: Duration) {
        self.advance(by);
        *zeno_core::diagnostics::poison::lock(&self.waited, "the fake clock") += by;
    }

    pub fn set_utc_offset_s(&self, offset_s: i32) {
        self.lock().2 = offset_s;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, Duration, i32)> {
        zeno_core::diagnostics::poison::lock(&self.readings, "the fake clock")
    }
}

impl Default for FakeClock {
    fn default() -> FakeClock {
        FakeClock::new()
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.lock().0
    }

    fn monotonic(&self) -> Duration {
        self.lock().1
    }

    fn thread_cpu(&self) -> Duration {
        let waited = *zeno_core::diagnostics::poison::lock(&self.waited, "the fake clock");
        self.lock().1.saturating_sub(waited)
    }

    fn utc_offset_s(&self, _at_ms: u64) -> i32 {
        self.lock().2
    }
}

/// Where each plugin's durable state is kept.
pub trait PluginStore: Send + Sync {
    fn load(&self, plugin: &PluginIdentity) -> Result<Option<Stored>, StoreError>;
    fn save(&self, plugin: &PluginIdentity, stored: &Stored) -> Result<(), StoreError>;
    /// Removes the state of every plugin named `plugin` but those in `keep`, and says whether
    /// there was any.
    fn remove_all_but(
        &self,
        plugin: &PluginId,
        keep: &[PluginIdentity],
    ) -> Result<bool, StoreError>;
    /// Makes the state kept under `heir`'s name alone, if there is any, the state of `heir`, and
    /// says whether there was any. It replaces any that `heir` has, which is older: only a Zeno
    /// that knows plugins by name alone writes such a state.
    fn adopt(&self, heir: &PluginIdentity) -> Result<bool, StoreError>;
}

pub use crate::records::{ClosedPane, Group, Pane, reopenable};

/// The panes, groups and machines as one handler sees them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub panes: Vec<Arc<Pane>>,
    pub workspace: crate::workspace::Workspace,
    /// Panes that are closed and can still be reopened.
    pub closed: Vec<ClosedPane>,
    pub groups: Vec<Arc<Group>>,
    pub participants: BTreeMap<String, String>,
    pub machine: Machine,
    pub machines: Vec<MachineStatus>,
    /// The machine whose windows show these panes, as `Pane::machine` names it, or none for this
    /// one.
    pub workstation: Option<String>,
    pub holdings: Vec<Holding>,
    pub plugin_holdings: BTreeMap<String, Vec<Holding>>,
    pub person: Person,
}

impl World {
    /// `holdings`, this world's own, with the posts `plugin` made on its own account.
    pub(crate) fn with_own_holdings(
        &self,
        mut holdings: Vec<Holding>,
        plugin: &str,
    ) -> Vec<Holding> {
        for own in self.plugin_holdings.get(plugin).into_iter().flatten() {
            let normal = holdings
                .iter_mut()
                .find(|held| held.group == own.group && held.member == own.member);
            if let Some(held) = normal {
                if own.first < held.first {
                    held.first = own.first;
                    held.first_at_ms = own.first_at_ms;
                }
                held.authors.extend(own.authors.iter().cloned());
                held.revision = None;
            } else {
                holdings.push(own.clone());
            }
        }
        holdings
    }

    /// A pane by its id, callsign or a participant name used in a group.
    pub fn pane(&self, reference: &str) -> Option<&Pane> {
        if let Some((name, machine)) = zeno_msg::split_machine(reference) {
            return self
                .panes
                .iter()
                .find(|pane| !pane.owned && pane.machine == machine && pane.named(name))
                .map(Arc::as_ref);
        }
        let named = self.panes.iter().find(|pane| pane.named(reference)).or_else(|| {
            let id = self.participants.get(reference)?;
            self.panes.iter().find(|pane| pane.record.pane == *id)
        });
        named.map(Arc::as_ref)
    }

    pub(crate) fn apply_local_facts(&mut self, report: &zeno_api::Pane) {
        if let Some(pane) = self.panes.iter_mut().find(|pane| {
            let live = &pane.record;
            pane.owned
                && live.pane == report.pane
                && live.reopened_after == report.reopened_after
                && live.harness == report.harness
                && live.directory == report.directory
                && live.session == report.session
                && live.context_generation == report.context_generation
        }) {
            let pane = Arc::make_mut(pane);
            pane.record.facts.clone_from(&report.facts);
            pane.record.compacting_itself = report.compacting_itself;
        }
    }

    pub fn knows_pane(&self, id: &str) -> bool {
        self.panes.iter().any(|pane| pane.record.pane == id) || self.closed(id).is_some()
    }

    /// A closed pane that can still be reopened, by its id.
    pub fn closed(&self, id: &str) -> Option<&ClosedPane> {
        self.closed.iter().find(|closed| closed.record.pane == id)
    }

    /// The closed panes, the last to close first.
    pub(crate) fn reopenable(&self) -> Vec<&ClosedPane> {
        let mut closed: Vec<_> = self.closed.iter().rev().collect();
        closed.sort_by_key(|closed| std::cmp::Reverse(closed.record.closed_at_ms));
        closed
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub daemon: String,
    pub name: String,
    pub version: String,
    /// The home directory there, which `~/` in a directory filter stands for.
    pub home: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MachineStatus {
    pub daemon: String,
    pub name: String,
    pub version: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Person {
    pub in_reach: bool,
}

/// Declares an enum that crosses to Lua as a lowercase word.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $word)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $word),+ }
            }

            pub fn parse(word: &str) -> Option<$name> {
                match word { $($word => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

words!(
    /// The state a pane shows.
    PaneState {
        Working => "working", Blocked => "blocked", Idle => "idle", Waiting => "waiting",
        Stuck => "stuck", Done => "done", Unknown => "unknown", Unreachable => "unreachable",
        Crashed => "crashed",
    }
);

words!(
    /// Where a pane's shown state came from (section 6.1).
    StateSource {
        Hook => "hook", Screen => "screen", Process => "process", Osc7501 => "osc7501",
        Link => "link", Osc133 => "osc133",
    }
);

words!(
    /// A pane's state without `done`: what the agent is doing, whoever has looked.
    Activity {
        Working => "working", Blocked => "blocked", Idle => "idle", Waiting => "waiting",
        Stuck => "stuck", Unknown => "unknown",
    }
);

words!(
    /// What the typist has queued for a pane.
    Pending { Compaction => "compaction", FollowUp => "follow_up", Line => "line" }
);

words!(
    /// Whether a notice posted now would wait for the participant's turn to end.
    Busy { Busy => "busy", Free => "free", Unknown => "unknown" }
);

words!(
    /// Where a member's wake stands.
    WakeState {
        None => "none", Pending => "pending", Rung => "rung", Unsent => "unsent", Held => "held",
    }
);

words!(
    /// What the daemon could read of a member's prompt.
    PromptRead { Empty => "empty", Covered => "covered", Unreadable => "unreadable" }
);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wait {
    pub number: Option<u64>,
    pub source: Option<String>,
    pub ends_on: Option<String>,
    pub limit_ms: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub reason: String,
    pub since_ms: u64,
    pub ran_out: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crash {
    pub number: Option<u64>,
    pub since_ms: u64,
    pub exit_status: i32,
    pub signal: String,
    pub report_path: String,
    pub report_pending: bool,
    pub harness: String,
    pub resumes: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orphan {
    pub number: Option<u64>,
    pub parent_closing: Option<u64>,
    pub parent_label: Option<String>,
    pub kept: bool,
    pub parent: String,
    pub since_ms: u64,
}

/// What the pane's harness manifest allows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one yes-or-no a plugin reads off `pane.can`, which this is the table of"
)]
pub struct Can {
    pub compact: bool,
    /// The compact line takes what to keep, so a compaction may be asked to keep something.
    pub compact_focus: bool,
    pub clear: bool,
    pub read_prompt: bool,
    pub r#type: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub number: Option<u64>,
    pub since_ms: Option<u64>,
    pub by: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub number: u64,
    pub since_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub number: u64,
    pub since_ms: u64,
    pub reported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadInput {
    pub number: u64,
    pub since_ms: u64,
    pub program: String,
    pub bytes: u32,
    pub pid: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unread {
    pub program: String,
    pub bytes: u64,
}

/// What one member of one group holds unread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
// Each flag is one the daemon's own answer about a holding carries.
#[allow(clippy::struct_excessive_bools)]
pub struct Holding {
    pub member: String,
    pub pane: Option<String>,
    pub group: String,
    /// The sequence number of the first message it has not read.
    pub first: u64,
    pub first_at_ms: u64,
    pub authors: Vec<String>,
    pub woken: bool,
    pub wake: WakeState,
    pub held_reason: Option<String>,
    pub can_ring: bool,
    pub prompt: PromptRead,
    pub closed: Option<Closed>,
    pub revision: Option<zeno_verbs::HoldingRevision>,
    #[serde(flatten)]
    pub delivery: HoldingDelivery,
    /// The machine that knows is not reachable, so this is the last it said.
    pub stale: bool,
}

impl Default for Holding {
    fn default() -> Holding {
        Holding {
            member: String::new(),
            pane: None,
            group: String::new(),
            first: 0,
            first_at_ms: 0,
            authors: Vec::new(),
            woken: false,
            wake: WakeState::None,
            held_reason: None,
            can_ring: true,
            prompt: PromptRead::Empty,
            closed: None,
            revision: None,
            delivery: HoldingDelivery::default(),
            stale: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Closed {
    pub by: Vec<String>,
    pub at_ms: u64,
    pub callsign: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HoldingDelivery {
    #[serde(skip)]
    pub activity: Option<Activity>,
    #[serde(skip)]
    pub state_since_ms: Option<u64>,
    pub agent_starting: bool,
    pub parents: Vec<String>,
    pub grid: Option<HeldGrid>,
    pub zoomed_on: Option<String>,
    pub zoomed_more: u32,
    pub prompt_diagnosis: Option<PromptDiagnosis>,
    pub drawn_ms_ago: Option<u64>,
    pub held_kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldGrid {
    pub cols: u32,
    pub rows: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptDiagnosis {
    pub rule: Option<String>,
    pub shape: String,
    pub title_shape: String,
}

/// Declares the observation kinds, each with its name and its bit in [`Wanted`].
macro_rules! kinds {
    ($($variant:ident => $name:literal [$($field:literal),*] $meaning:literal),+ $(,)?) => {
        /// What an observation is about (section 6.1).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Kind {
            $($variant,)+
            /// `plugin.<id>.<namespace>.<name>`: another plugin called `zeno.emit`.
            Plugin,
        }

        impl Kind {
            /// Every kind a daemon sends, without `Plugin`.
            pub const NAMED: &'static [Kind] = &[$(Kind::$variant),+];

            /// The kind's name. `Plugin` has none of its own: its observation carries it.
            pub fn name(self) -> &'static str {
                match self {
                    $(Kind::$variant => $name,)+
                    Kind::Plugin => "plugin",
                }
            }

            pub fn fields(self) -> &'static [&'static str] {
                match self {
                    $(Kind::$variant => &[$($field),*],)+
                    Kind::Plugin => &["plugin", "namespace", "name", "value"],
                }
            }

            pub(crate) fn meaning(self) -> &'static str {
                match self {
                    $(Kind::$variant => $meaning,)+
                    Kind::Plugin => "Another plugin called zeno.emit.",
                }
            }

            pub fn parse(name: &str) -> Option<Kind> {
                match name {
                    $($name => Some(Kind::$variant),)+
                    _ if name.starts_with("plugin.") => Some(Kind::Plugin),
                    _ => None,
                }
            }
        }
    };
}

kinds!(
    PaneOpened => "pane.opened" [] "A pane opened or reopened.",
    PaneClosed => "pane.closed" ["reason", "by", "last"] "A pane closed. Last holds its final record. A linked close may have no reason or closer.",
    PaneForgotten => "pane.forgotten" [] "A closed pane can no longer be reopened.",
    PaneChanged => "pane.changed" ["changed"] "A top-level pane field changed. Title and last_input_at_ms are quiet.",
    PaneState => "pane.state" ["from", "to", "from_source", "source"] "State, state source, reachability, rest, block, wait or the question its type asks changed.",
    PaneFacts => "pane.facts" ["changed"] "An agent's facts changed. Changed lists the fact names.",
    PaneSession => "pane.session" ["from", "to", "change"] "Session, context generation or self-compaction changed. From and to are session IDs.",
    PaneHarness => "pane.harness" ["from", "to"] "Harness or capabilities changed.",
    PaneMoved => "pane.moved" ["from", "to"] "The pane changed its working directory.",
    PaneUnreadInput => "pane.unread_input" [] "Unread input appeared, changed or cleared.",
    PaneTurn => "pane.turn" ["by"] "The turn or work episode changed.",
    PaneParent => "pane.parent" [] "Parent or orphan state changed.",
    PaneTypeEvent => "pane.type_event" ["event", "value", "field", "revision"] "The pane's type told of an event, which event names and value holds, or changed the field that field names.",
    MsgPosted => "msg.posted" ["entry"] "A post was kept in a group. The entry includes up to 4 KiB of its body.",
    MsgAnswered => "msg.answered" ["question", "entry", "operation", "data", "answer", "reply"] "The person answered a tracked post from this plugin. Question and entry are the numbers of the post and its answer in the group. Answer is the option picked, and reply is the text typed.",
    MsgRead => "msg.read" ["member", "place"] "A member's read position moved in a group this daemon keeps or replicates.",
    MsgHolding => "msg.holding" ["member", "holding"] "A holding began, changed or ended.",
    PersonReach => "person.reach" ["in_reach"] "The person came into or went out of reach.",
    MachineChanged => "machine.changed" ["daemon", "state"] "Link state changed. A first too_old contact can have no daemon ID.",
    IntentEnded => "intent.ended" ["operation", "submission", "intent", "outcome", "step", "reason", "guard", "already", "attempt", "retry_at_ms", "data", "program", "killed", "typed", "callsign", "revision", "tab", "window", "helpers", "id", "listen", "url", "message", "result"] "An intent this plugin submitted ended.",
    Timer => "timer" ["key", "data", "late_ms", "attempt"] "A durable timer came due.",
    UiFeedback => "ui.feedback" ["key", "generation", "signal", "window", "tab", "reason", "effect", "invocation", "subject", "button", "origin", "submission", "choice", "text"] "An overlay this plugin owns changed or received a response.",
    Resync => "resync" ["dropped"] "Events were dropped or a plugin was enabled.",
    ConfigChanged => "config.changed" [] "This plugin's settings changed.",
    DaemonStarted => "daemon.started" ["how"] "The daemon loaded its plugins after a start, restore or handoff.",
    WindowOpened => "window.opened" ["window"] "The workspace now records a window as open.",
    WindowClosed => "window.closed" ["window"] "The workspace now records a window as closed.",
    WindowFocused => "window.focused" ["window"] "The workspace records a different window in front.",
    WindowFrameChanged => "window.frame_changed" ["window", "frame", "display"] "A window's recorded frame or display changed.",
    DisplaysChanged => "displays.changed" ["displays"] "The displays the workstation reported changed.",
    TabOpened => "tab.opened" ["window", "tab"] "A tab joined the workspace.",
    TabClosed => "tab.closed" ["window", "tab"] "A tab left the workspace.",
    TabFocused => "tab.focused" ["window", "tab"] "An open window has a different active tab.",
    TabReordered => "tab.reordered" ["window", "tabs"] "A window's existing tabs changed order or a tab moved into the window. Tabs lists the resulting order.",
    PaneFocused => "pane.focused" ["window", "tab", "daemon"] "The workstation keyboard moved to this pane.",
);

/// Which observation kinds any loaded listener wants, so that a daemon builds no others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wanted(u64);

impl Wanted {
    pub const NONE: Wanted = Wanted(0);
    pub const ALL: Wanted = Wanted(u64::MAX);

    pub fn bits(self) -> u64 {
        self.0
    }

    pub fn from_bits(bits: u64) -> Wanted {
        Wanted(bits)
    }

    pub fn wants(self, kind: Kind) -> bool {
        self.0 & (1 << kind as u64) != 0
    }

    pub fn add(&mut self, kind: Kind) {
        self.0 |= 1 << kind as u64;
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// What an observation is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Pane(String),
    Group(String),
    Machine(String),
    None,
}

/// One accepted change, as an owned value.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub kind: Kind,
    /// The full name of a `Kind::Plugin` observation, `plugin.<id>.<namespace>.<name>`. Unused otherwise.
    pub name: Option<String>,
    pub subject: Subject,
    /// False for a pane or group mirrored from a linked daemon.
    pub owned: bool,
    /// The one plugin this is for: an intent's outcome or a durable timer.
    pub to: Option<PluginIdentity>,
    /// Only delivered after the plugin has read holdings with `own = true`.
    pub own_holding: bool,
    /// Set by the daemon queue when one change produces several observations.
    pub batch_id: u64,
    /// The pane record for a local facts change, shared by that change's observations.
    pub pane_after: Option<Arc<zeno_api::Pane>>,
    /// The linked pane and its machine as accepted by the mirror.
    pub linked_pane: Option<Arc<Pane>>,
    /// On a close: the pane's daemon is too old to say when it can no longer be reopened, so no
    /// `pane.forgotten` follows. The pane may still be reopened.
    pub forgetting_unreported: bool,
    pub at_ms: u64,
    /// The event's own fields.
    pub body: JsonMap,
}

impl Observation {
    pub fn new(kind: Kind, subject: Subject, at_ms: u64) -> Observation {
        Observation {
            kind,
            name: None,
            subject,
            owned: true,
            to: None,
            own_holding: false,
            batch_id: 0,
            pane_after: None,
            linked_pane: None,
            forgetting_unreported: false,
            at_ms,
            body: JsonMap::new(),
        }
    }

    /// An observation routed by a pane's identity and owner.
    pub fn about(kind: Kind, pane: &Pane, at_ms: u64) -> Observation {
        Observation {
            owned: pane.owned,
            ..Observation::new(kind, Subject::Pane(pane.record.pane.clone()), at_ms)
        }
    }

    #[must_use]
    pub fn with(mut self, field: &str, value: impl Into<Json>) -> Observation {
        debug_assert!(
            self.kind.fields().contains(&field),
            "unexpected {} field {field}",
            self.kind.name()
        );
        self.body.insert(field.to_string(), value.into());
        self
    }

    pub(crate) fn plugin_event(
        mut self,
        plugin: &str,
        namespace: &str,
        name: &str,
        value: Json,
    ) -> Observation {
        self.name = Some(format!("plugin.{plugin}.{namespace}.{name}"));
        self.with("plugin", plugin)
            .with("namespace", namespace)
            .with("name", name)
            .with("value", value)
    }

    #[must_use]
    pub fn only_for(mut self, plugin: &PluginIdentity) -> Observation {
        self.to = Some(plugin.clone());
        self
    }

    /// The name a listener registered for matches against.
    pub fn kind_name(&self) -> &str {
        match (&self.kind, &self.name) {
            (Kind::Plugin, Some(name)) => name,
            (kind, _) => kind.name(),
        }
    }
}

/// When a plugin's post reaches an agent: at once, or once it is idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    Now,
    WhenIdle,
}

/// What every intent takes beside its own fields (`docs/contracts.md`, sections 4.3 and 4.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Guards {
    /// What must still be as the caller saw it, checked by the daemon that owns each fact.
    #[serde(skip_serializing_if = "Expect::is_empty")]
    pub expect: Expect,
    /// Conditions that refuse the intent as it is taken up.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unless: Vec<Unless>,
    /// How long a try has before it is given up. Ten minutes when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub give_up_after_ms: Option<u64>,
}

/// Says whether the code of a pane that asked for something is the pane's still.
#[derive(Clone)]
pub struct StillRuns(Arc<dyn Fn() -> bool + Send + Sync>);

impl StillRuns {
    pub(crate) fn new(runs: impl Fn() -> bool + Send + Sync + 'static) -> StillRuns {
        StillRuns(Arc::new(runs))
    }

    #[must_use]
    pub fn is_current(&self) -> bool {
        (self.0)()
    }
}

impl std::fmt::Debug for StillRuns {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("StillRuns").field(&self.is_current()).finish()
    }
}

impl PartialEq for StillRuns {
    fn eq(&self, other: &StillRuns) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A request to change something (section 6.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum Intent {
    Workspace {
        #[serde(flatten)]
        change: crate::workspace::Change,
        guards: Guards,
    },
    Compact {
        pane: String,
        focus: Option<String>,
        #[serde(rename = "then_prompt")]
        then: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    Clear {
        pane: String,
        #[serde(rename = "then_prompt")]
        then: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    Type {
        pane: String,
        text: String,
        turn_by: TurnBy,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Runs a method of the pane's type.
    Call {
        pane: String,
        method: String,
        #[serde(default, skip_serializing_if = "JsonMap::is_empty")]
        args: JsonMap,
        /// The pane it is called from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<String>,
        /// The panes whose methods led to this call, the first one first.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        through: Vec<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Types text, then keys, then Return into any terminal pane at once, as `zeno pane send`
    /// does.
    Send {
        pane: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        enter: bool,
        /// Adds to a draft the agent's prompt holds, which otherwise refuses the text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        append: bool,
        /// Reads the pane back until the send shows.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirm: bool,
        /// Sends a line longer than the pane's terminal takes.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    Close {
        pane: String,
        /// The pane closes as part of its parent's closing, so reopening the parent reopens it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_parent: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        after_turn: bool,
        /// Of a pane whose own code asks for this.
        #[serde(skip)]
        by_own: Option<StillRuns>,
        #[serde(flatten)]
        guards: Guards,
    },
    Post {
        /// The pane the post is about, which its `expect` and `unless` are checked against.
        #[serde(rename = "pane")]
        about: Option<String>,
        /// Participant names or pane ids. [`PERSON`] is the person.
        to: Vec<String>,
        group: Option<String>,
        /// The participants whose conversation it goes in, when no group is named.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        between: Vec<String>,
        body: String,
        /// When it reaches its recipients, against the group's own delivery; none for the
        /// group's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<Delivery>,
        options: Vec<String>,
        /// The option the plugin recommends, as written in `options`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommended: Option<String>,
        /// The post needs no answer.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_reply: bool,
        /// Set for a tracked post. The group's home keeps this metadata and hands it back with
        /// the person's answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raised: Option<Raise>,
        /// Set for a program's post. A plugin's is Zeno's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        program: Option<Box<ProgramPost>>,
        #[serde(flatten)]
        guards: Guards,
    },
    Ring {
        member: String,
        group: String,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Makes a message group, or changes one wherever it is kept.
    Group {
        group: String,
        #[serde(flatten)]
        change: GroupChange,
        /// The participant a program changes it as. A plugin's change is Zeno's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        program: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Makes or removes an SSH forward on this daemon, whichever machine its pane is on.
    Forward {
        #[serde(flatten)]
        change: ForwardChange,
        #[serde(flatten)]
        guards: Guards,
    },
    Rename {
        pane: String,
        /// None takes the pane's name away.
        name: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    Color {
        pane: String,
        /// None takes the pane's color away.
        color: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Starts what the pane's type runs again.
    RestartType {
        pane: String,
        /// Forget what the type saved first.
        start_over: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    Quiet {
        pane: String,
        quiet: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    /// The verbs `mark_seen` and `mark_unread`.
    Seen {
        pane: String,
        seen: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    /// The verbs `hide` and `show`.
    Hidden {
        pane: String,
        hidden: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Ends the pane's agent and starts it again in its session, with `env` set for it.
    Restart {
        pane: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Makes a pane, as `zeno pane new` does with no window placing it. Its guards are about
    /// `helper_of`, the one pane it names.
    New {
        /// The id to give it, drawn by whoever asks. None has the daemon draw one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<String>,
        /// The daemon to make it on, by its identity. None is the one the plugin runs on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// A shell line for the pane's shell to run as it starts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The pane it is a helper of: hidden in the tab that pane's helpers share.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        helper_of: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
        /// None is quiet for a helper and not quiet for any other pane.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quiet: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        show_in_sidebar: Option<bool>,
        #[serde(flatten)]
        typed: NewPaneType,
        /// Optional workspace placement: tab, window, split, or floating placement.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placement: Option<NewPlacement>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Brings back a closed pane, as `zeno pane reopen` does.
    Reopen {
        /// Its id, or its callsign as it closed.
        pane: String,
        /// The daemon it closed on, by its identity or its name here. None is found by `pane`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        focus: bool,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Makes a helper, or every helper of a pane, the helper of `parent`, as `zeno pane adopt`
    /// does. Its guards are about the one helper.
    Adopt {
        #[serde(flatten)]
        whom: Adoptees,
        parent: String,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Makes a canvas pane holding `document`, as `zeno canvas open` does. Its guards are
    /// about the pane it is placed beside.
    CanvasOpen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(with = "crate::canvas_document")]
        document: CanvasDocument,
        /// None is a tab of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beside: Option<Beside>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        show_in_sidebar: Option<bool>,
        #[serde(flatten)]
        guards: Guards,
    },
    /// Replaces a canvas's document whole.
    CanvasWrite {
        pane: String,
        #[serde(with = "crate::canvas_document")]
        document: CanvasDocument,
        #[serde(flatten)]
        guards: Guards,
    },
}

/// The type a pane is made with, and its arguments by name. No name is a shell.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewPaneType {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "JsonMap::is_empty")]
    pub args: JsonMap,
}

impl NewPaneType {
    /// Reads the arguments as a request carries them: a JSON object, or empty for none.
    pub fn read(name: Option<String>, args_json: &str) -> Result<NewPaneType, String> {
        let args = match args_json {
            "" => JsonMap::new(),
            json => serde_json::from_str(json).map_err(|error| {
                format!("the type's arguments are not a JSON object: {error}; nothing was made")
            })?,
        };
        Ok(NewPaneType { name, args })
    }

    /// The arguments as a request carries them.
    pub fn args_json(&self) -> String {
        if self.args.is_empty() { String::new() } else { Json::from(self.args.clone()).to_string() }
    }
}

/// Workspace placement options for `zeno.pane.new`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewPlacement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floating: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<crate::workspace::Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
    /// The pane to split, in place of its tab's selected pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
    /// The share of the split the existing pane keeps, as a whole percentage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio_percent: Option<u8>,
}

impl NewPlacement {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Where a new canvas goes when it splits a pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beside {
    pub pane: String,
    /// None is `right`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// The share of the split the existing pane keeps. None is half.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio_percent: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Up => "up",
            Side::Down => "down",
        }
    }

    pub fn parse(word: &str) -> Option<Side> {
        match word {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            "up" => Some(Side::Up),
            "down" => Some(Side::Down),
            _ => None,
        }
    }
}

/// A step of a URL canvas's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasMove {
    Reload,
    Back,
    Forward,
}

impl CanvasMove {
    pub fn as_str(self) -> &'static str {
        match self {
            CanvasMove::Reload => "reload",
            CanvasMove::Back => "back",
            CanvasMove::Forward => "forward",
        }
    }
}

/// A picture of a canvas's page, as the window drawing it shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasScreenshot {
    pub png: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
}

/// Where a canvas's page is after a scroll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasScrolled {
    pub y_css_px: f64,
    /// The whole page's height, and how much of it shows at once.
    pub height_css_px: f64,
    pub visible_css_px: f64,
}

/// A picture of a whole window, chrome and terminals included.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowScreenshot {
    pub png: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
    pub width_points: f64,
    pub height_points: f64,
}

/// What a read of a pane found: `Matches` when it asked for a search, and `Text` otherwise.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneRead {
    Text(zeno_api::PaneText),
    Matches(zeno_api::PaneMatches),
}

/// The entries of a group's log a plugin asks for: the newest `limit` of those numbered above
/// `after`, up to and including `through`, where 0 is up to the newest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryAsked {
    pub group: String,
    pub after: u64,
    pub through: u64,
    pub limit: u32,
}

/// A canvas's document as a plugin reads it. `body` is bytes, since a canvas may hold an image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasRead {
    pub revision: u64,
    /// `markdown`, `html`, `image` or `url`.
    pub kind: &'static str,
    pub body: Vec<u8>,
    /// An image's media type. Empty otherwise.
    pub image_type: String,
    pub title: String,
    /// The identity of the daemon whose machine a `url`'s loopback address means, or empty for the
    /// canvas's own.
    pub daemon: String,
    pub script_errors: Option<zeno_core::canvas::ScriptErrors>,
}

/// What a program's post says that a plugin's cannot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramPost {
    /// The participant it is posted as.
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answering: Option<Answering>,
}

/// The question a post answers, and the option it picks; empty to answer in its own words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answering {
    pub question: u64,
    pub answer: String,
}

/// What a tracked post keeps for its answer (`docs/contracts.md`, section 5.9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raise {
    /// The `source` of the [`PluginIdentity`] that raises it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Json::is_null")]
    pub data: Json,
}

/// The person's answer to a plugin's tracked post, as reported by the group's home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerAnswer {
    pub operation: String,
    pub pane: Option<String>,
    pub data: Json,
    pub group: String,
    /// The entry numbers of the tracked post and its answer.
    pub question: u64,
    pub entry: u64,
    /// The option picked, or the text typed.
    pub answer: Option<String>,
    pub reply: Option<String>,
}

/// The answer a plugin hears, built the same way by a daemon and a test's host.
pub fn msg_answered(plugin: &PluginIdentity, answer: &BannerAnswer, at_ms: u64) -> Observation {
    let subject = answer.pane.clone().map_or(Subject::None, Subject::Pane);
    let mut answered = Observation::new(Kind::MsgAnswered, subject, at_ms)
        .only_for(plugin)
        .with("operation", answer.operation.as_str())
        .with("question", answer.question)
        .with("entry", answer.entry);
    // An answer can name both the conversation and the pane it concerns.
    answered.body.insert("group".to_string(), answer.group.as_str().into());
    if !answer.data.is_null() {
        answered = answered.with("data", answer.data.clone());
    }
    if let Some(picked) = &answer.answer {
        answered = answered.with("answer", picked.as_str());
    }
    if let Some(reply) = &answer.reply {
        answered = answered.with("reply", reply.as_str());
    }
    answered
}

/// What `zeno.pane.call_latest` asks for.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LatestCall {
    pub pane: String,
    pub method: String,
    pub args: JsonMap,
    /// The pane it is called from.
    #[serde(skip)]
    pub caller: Option<String>,
    /// The panes whose methods led to this call, the first one first.
    #[serde(skip)]
    pub through: Vec<String>,
}

/// Whom an `adopt` gives a new parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adoptees {
    Pane(String),
    /// Every helper of this pane, which may have closed, on every machine.
    HelpersOf(String),
}

/// Before the old parent in the target of an `adopt` of all its helpers.
const HELPERS_OF: &str = "helpers_of ";

/// The person, as a post's recipient.
pub const PERSON: &str = zeno_msg::HUMAN;

impl Intent {
    pub fn verb(&self) -> Verb {
        match self {
            Intent::Compact { .. } => Verb::Compact,
            Intent::Clear { .. } => Verb::Clear,
            Intent::Type { .. } => Verb::Type,
            Intent::Send { .. } => Verb::Send,
            Intent::Call { .. } => Verb::Call,
            Intent::Close { .. } => Verb::Close,
            Intent::Post { .. } => Verb::Post,
            Intent::Ring { .. } => Verb::Ring,
            Intent::Group { change, .. } => change.verb(),
            Intent::Forward { change, .. } => change.verb(),
            Intent::Rename { .. } => Verb::Rename,
            Intent::Color { .. } => Verb::Color,
            Intent::RestartType { .. } => Verb::RestartType,
            Intent::Quiet { .. } => Verb::Quiet,
            Intent::Seen { seen: true, .. } => Verb::MarkSeen,
            Intent::Seen { seen: false, .. } => Verb::MarkUnread,
            Intent::Hidden { hidden: true, .. } => Verb::Hide,
            Intent::Hidden { hidden: false, .. } => Verb::Show,
            Intent::Restart { .. } => Verb::Restart,
            Intent::New { .. } => Verb::New,
            Intent::Reopen { .. } => Verb::Reopen,
            Intent::Adopt { .. } => Verb::Adopt,
            Intent::CanvasOpen { .. } => Verb::CanvasOpen,
            Intent::CanvasWrite { .. } => Verb::CanvasWrite,
            Intent::Workspace { change, .. } => change.verb(),
        }
    }

    pub fn name(&self) -> &'static str {
        self.verb().as_str()
    }

    /// Drops what only carrying the intent out needs and nothing reads once its try has ended:
    /// a canvas document's body, which is megabytes to keep for as long as a binding is kept, and
    /// what a send typed or a method was given, which can be a secret.
    pub fn shed(&mut self) {
        if let Intent::CanvasOpen { document, .. } | Intent::CanvasWrite { document, .. } = self {
            document.bytes = Vec::new();
        }
        if let Intent::Send { text, keys, .. } = self {
            *text = String::new();
            *keys = Vec::new();
        }
        if let Intent::Call { args, .. } = self {
            *args = JsonMap::new();
        }
    }

    /// The pane the intent acts on or is about, when there is one.
    pub fn pane(&self) -> Option<&str> {
        match self {
            Intent::Compact { pane, .. }
            | Intent::Clear { pane, .. }
            | Intent::Type { pane, .. }
            | Intent::Send { pane, .. }
            | Intent::Call { pane, .. }
            | Intent::Close { pane, .. }
            | Intent::Rename { pane, .. }
            | Intent::Color { pane, .. }
            | Intent::RestartType { pane, .. }
            | Intent::Quiet { pane, .. }
            | Intent::Seen { pane, .. }
            | Intent::Hidden { pane, .. }
            | Intent::Restart { pane, .. }
            | Intent::CanvasWrite { pane, .. }
            | Intent::Adopt { whom: Adoptees::Pane(pane), .. } => Some(pane),
            Intent::Post { about, .. } => about.as_deref(),
            Intent::New { helper_of, .. } => helper_of.as_deref(),
            Intent::CanvasOpen { beside, .. } => beside.as_ref().map(|beside| beside.pane.as_str()),
            // Guards read a live pane, and a closed one has nothing to read.
            Intent::Ring { .. }
            | Intent::Group { .. }
            | Intent::Forward { .. }
            | Intent::Reopen { .. }
            | Intent::Adopt { whom: Adoptees::HelpersOf(_), .. } => None,
            Intent::Workspace { change, .. } => change.pane(),
        }
    }

    pub fn guards(&self) -> &Guards {
        match self {
            Intent::Compact { guards, .. }
            | Intent::Clear { guards, .. }
            | Intent::Type { guards, .. }
            | Intent::Send { guards, .. }
            | Intent::Call { guards, .. }
            | Intent::Close { guards, .. }
            | Intent::Post { guards, .. }
            | Intent::Ring { guards, .. }
            | Intent::Group { guards, .. }
            | Intent::Forward { guards, .. }
            | Intent::Rename { guards, .. }
            | Intent::Color { guards, .. }
            | Intent::RestartType { guards, .. }
            | Intent::Quiet { guards, .. }
            | Intent::Seen { guards, .. }
            | Intent::Hidden { guards, .. }
            | Intent::Restart { guards, .. }
            | Intent::New { guards, .. }
            | Intent::Reopen { guards, .. }
            | Intent::Adopt { guards, .. }
            | Intent::CanvasOpen { guards, .. }
            | Intent::CanvasWrite { guards, .. }
            | Intent::Workspace { guards, .. } => guards,
        }
    }

    /// Whether it is a post to the person alone, which Zeno keeps to one notice for a dialog
    /// or a closing and puts in the person's conversation with the pane it is about.
    pub fn tells_person(&self) -> bool {
        matches!(self, Intent::Post { to, group: None, between, program: None, .. }
            if between.is_empty() && matches!(to.as_slice(), [one] if one == PERSON))
    }

    /// Whether its line is followed by a prompt, which is its step `then`.
    pub fn follows(&self) -> bool {
        let then = match self {
            Intent::Compact { then, .. } | Intent::Clear { then, .. } => then.as_deref(),
            _ => None,
        };
        then.is_some_and(|then| !then.trim().is_empty())
    }

    /// What an operation's name is bound to by this intent (`docs/contracts.md`, section 4.4):
    /// its verb, and its pane, or its group and recipients, or its group and members. For a method
    /// it is the pane and the method. A call
    /// under the name with any of these different is `operation_reused`, and no other field is
    /// compared.
    pub fn work(&self) -> asked::Work {
        let target = match self {
            Intent::Compact { pane, .. }
            | Intent::Clear { pane, .. }
            | Intent::Type { pane, .. }
            | Intent::Send { pane, .. }
            | Intent::Close { pane, .. }
            | Intent::Rename { pane, .. }
            | Intent::Color { pane, .. }
            | Intent::RestartType { pane, .. }
            | Intent::Quiet { pane, .. }
            | Intent::Seen { pane, .. }
            | Intent::Hidden { pane, .. }
            | Intent::Restart { pane, .. }
            | Intent::Reopen { pane, .. }
            | Intent::CanvasWrite { pane, .. }
            | Intent::Adopt { whom: Adoptees::Pane(pane), .. } => pane.clone(),
            Intent::Call { pane, method, .. } => format!("{pane} {method}"),
            Intent::CanvasOpen { beside, .. } => {
                beside.as_ref().map(|beside| beside.pane.clone()).unwrap_or_default()
            }
            Intent::Post { to, group, between, .. } => {
                let sorted = |names: &[String]| {
                    let mut names = names.to_vec();
                    names.sort();
                    names.join("\n")
                };
                let conversation = match group {
                    Some(group) => group.clone(),
                    None => sorted(between),
                };
                format!("{conversation}\n\n{}", sorted(to))
            }
            Intent::Ring { member, group, .. } => format!("{group}\n{member}"),
            Intent::Group { group, change, .. } => change.target(group),
            Intent::Forward { change, .. } => change.target(),
            Intent::New { machine, .. } => machine.clone().unwrap_or_default(),
            Intent::Adopt { whom: Adoptees::HelpersOf(old), .. } => format!("{HELPERS_OF}{old}"),
            Intent::Workspace { change, .. } => change.target(),
        };
        asked::Work { verb: self.verb(), target }
    }

    /// The intent as the flat table a plugin's call was given, with `intent` naming it.
    pub fn described(&self) -> JsonMap {
        match serde_json::to_value(self) {
            Ok(Json::Object(mut fields)) => {
                fields.retain(|name, value| {
                    !value.is_null() && name != "raised" && name != "program" && name != "verb"
                });
                // Two verbs share a variant, told apart by a flag, so the variant's own tag
                // would call `hide` and `show` both `hidden`.
                fields.insert("intent".to_string(), Json::String(self.name().to_string()));
                if let Intent::Workspace {
                    change: crate::workspace::Change::Batch { changes },
                    ..
                } = self
                {
                    fields.insert(
                        "changes".to_string(),
                        Json::Array(changes.iter().map(|change| batched(change).into()).collect()),
                    );
                }
                fields
            }
            _ => JsonMap::new(),
        }
    }
}

/// One change of a batch as the plugin wrote it: its verb's word and its fields.
fn batched(change: &crate::workspace::Change) -> JsonMap {
    let mut fields = match serde_json::to_value(change) {
        Ok(Json::Object(fields)) => fields,
        _ => JsonMap::new(),
    };
    fields.retain(|name, value| !value.is_null() && name != "verb");
    fields.insert("verb".to_string(), Json::String(change.verb().as_str().to_string()));
    fields
}

/// How a call of a verb stands as it returns (`docs/contracts.md`, section 5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    /// The number the daemon gave the try this call began or found. None when the call itself
    /// was refused, which begins no try.
    pub submission: Option<u64>,
    /// None while the try is in flight. Otherwise the refusal of the call, or the ending the
    /// operation's binding remembers.
    pub ending: Option<Ending>,
}

impl Called {
    /// A call refused before any try began.
    pub fn refused(reason: Reason) -> Called {
        Called { submission: None, ending: Some(Ending::refused(reason)) }
    }
}

/// A binding as the daemon that was asked keeps it, as far as the runtime reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub work: asked::Work,
    /// The pane the verb acts on, for a verb that acts on one.
    pub pane: Option<String>,
    /// The number of the binding's current try.
    pub submission: u64,
    /// None while that try is in flight.
    pub ending: Option<Ending>,
    /// How a try that ended `no_answer` really ended, once this daemon's record of it says. The
    /// plugin was told `ending`, and what a repeat takes goes by that.
    pub recorded: Option<Ending>,
    pub ended_at_ms: Option<u64>,
}

impl Bound {
    pub fn of(binding: &asked::Binding) -> Bound {
        let on_a_pane = !matches!(
            binding.work.verb,
            Verb::Post
                | Verb::Ring
                | Verb::GroupNew
                | Verb::GroupSet
                | Verb::GroupAdd
                | Verb::GroupRemove
                | Verb::GroupDelete
                | Verb::GroupPause
                | Verb::GroupResume
                | Verb::MsgOpen
                | Verb::MsgClose
                | Verb::ForwardAdd
                | Verb::ForwardRemove
                | Verb::ForwardOpen
                | Verb::New
                | Verb::CanvasOpen
                | Verb::WindowNew
                | Verb::WindowClose
                | Verb::WindowForget
                | Verb::WindowFocus
                | Verb::WindowSetFrame
                | Verb::WindowSetSidebar
                | Verb::WorkspaceBatch
                | Verb::TabNew
                | Verb::TabFocus
                | Verb::TabReorder
                | Verb::TabRename
                | Verb::TabColor
                | Verb::TabClose
                | Verb::TabHide
                | Verb::TabZoom
                | Verb::TabUnzoom
        ) && !binding.work.target.starts_with(HELPERS_OF);
        Bound {
            work: binding.work.clone(),
            pane: on_a_pane.then(|| {
                let target = &binding.work.target;
                let called = target.split_once(' ').filter(|_| binding.work.verb == Verb::Call);
                called.map_or(target.as_str(), |(pane, _)| pane).to_string()
            }),
            submission: binding.submission,
            ending: binding.ending().cloned(),
            recorded: None,
            ended_at_ms: binding.ended_at_ms,
        }
    }
}

/// The ending an `intent.ended` carries, read back off its fields.
pub fn ending_of(ended: &Observation) -> Option<Ending> {
    let body = &ended.body;
    let word = |name: &str| body.get(name).and_then(Json::as_str);
    Some(Ending {
        outcome: zeno_verbs::Outcome::parse(word("outcome")?)?,
        reason: word("reason").and_then(Reason::parse),
        guard: word("guard").and_then(zeno_verbs::GuardWord::parse),
        step: word("step").and_then(zeno_verbs::Step::parse).unwrap_or(zeno_verbs::Step::Line),
        already: body.get("already").and_then(Json::as_bool).unwrap_or(false),
        detail: word("intent").and_then(Verb::parse).and_then(|verb| {
            Detail::of_fields(verb, |name| match (name, &ended.subject) {
                // The pane a verb made is the event's pane, which is no field of its body.
                ("pane", Subject::Pane(pane)) => Some(Field::Text(pane.clone())),
                ("result", _) => body.get(name).cloned().map(Field::Json),
                _ => match body.get(name)? {
                    Json::String(text) => Some(Field::Text(text.clone())),
                    Json::Bool(flag) => Some(Field::Bool(*flag)),
                    Json::Number(number) => number.as_i64().map(Field::Int),
                    Json::Array(names) => {
                        let name = |name: &Json| name.as_str().map(str::to_string);
                        names.iter().map(name).collect::<Option<Vec<_>>>().map(Field::Names)
                    }
                    _ => None,
                },
            })
        }),
    })
}

/// The `intent.ended` a plugin hears once for each try that ends, built the same way by a
/// daemon and by a test's host. `described` is [`Intent::described`] of the intent that was
/// called, whose `intent` and `pane` the event repeats.
pub fn intent_ended(
    plugin: &PluginIdentity,
    operation: &str,
    submission: u64,
    described: &JsonMap,
    ending: &Ending,
    at_ms: u64,
) -> Observation {
    let word = |name: &str| described.get(name).and_then(Json::as_str).map(str::to_string);
    // A verb that made a pane is about no pane until it ends, and its ending is about that one.
    let detail = || ending.detail.iter().flat_map(Detail::fields);
    let made = detail().find_map(|(name, value)| match value {
        Field::Text(pane) if name == "pane" => Some(pane),
        _ => None,
    });
    let subject = made
        .or_else(|| word("pane"))
        .or_else(|| word("about"))
        .map(Subject::Pane)
        .or_else(|| word("group").map(Subject::Group))
        .unwrap_or(Subject::None);
    let mut ended = Observation::new(Kind::IntentEnded, subject, at_ms)
        .only_for(plugin)
        .with("operation", operation)
        .with("submission", submission)
        .with("intent", word("intent").unwrap_or_default())
        .with("outcome", ending.outcome.as_str())
        .with("step", ending.step.as_str());
    if let Some(reason) = ending.reason {
        ended = ended.with("reason", reason.as_str());
    }
    if let Some(guard) = ending.guard {
        ended = ended.with("guard", guard.as_str());
    }
    if ending.already {
        ended = ended.with("already", true);
    }
    for (name, value) in detail().filter(|(name, _)| *name != "pane") {
        ended = match value {
            Field::Text(text) => ended.with(name, text),
            Field::Bool(flag) => ended.with(name, flag),
            Field::Int(number) => ended.with(name, number),
            Field::Names(names) => ended.with(name, names),
            Field::Json(value) => ended.with(name, value),
        };
    }
    ended
}

/// What `expect` is compared with, read off a pane's record. A daemon checks a guard against
/// this, and `pane:expect(...)` builds a guard from it, so the two cannot name a fact
/// differently.
///
/// An episode is its `number` and the other fields the record has for it, without `since_ms`
/// and an unread input's `bytes` (`docs/contracts.md`, section 4.3): the number alone tells one
/// episode from the next.
pub fn pane_facts(pane: &Pane) -> PaneFacts {
    let text = |value: &str| Scalar::Text(value.to_string());
    let whole = |value: u64| Scalar::Int(i64::try_from(value).unwrap_or(i64::MAX));
    let numbered = |number: u64| EpisodeFacts { number: Some(number), fields: BTreeMap::new() };
    let mut episodes = BTreeMap::new();
    if let Some(work) = pane.record.work {
        let mut facts = numbered(work.number);
        facts.fields.insert("reported".to_string(), Scalar::Bool(work.reported));
        episodes.insert(zeno_verbs::Episode::Work, facts);
    }
    if let Some(rest) = pane.record.rest {
        episodes.insert(zeno_verbs::Episode::Rest, numbered(rest.number));
    }
    if let Some(block) = pane.record.block {
        episodes.insert(zeno_verbs::Episode::Block, numbered(block.number));
    }
    if let Some(wait) = &pane.record.wait {
        let mut facts = numbered(wait.number);
        facts.fields.insert("reason".to_string(), text(&wait.reason));
        facts.fields.insert("ran_out".to_string(), Scalar::Bool(wait.ran_out));
        if wait.source() != zeno_api::pane_wait::Source::Unspecified {
            let source = wait.source().as_str_name().trim_start_matches("SOURCE_");
            facts.fields.insert("source".to_string(), text(&source.to_ascii_lowercase()));
        }
        if let Some(ends_on) =
            wait.ends_on.and_then(|value| zeno_api::pane_wait::EndsOn::try_from(value).ok())
        {
            let ends_on = ends_on.as_str_name().trim_start_matches("ENDS_ON_");
            facts.fields.insert("ends_on".to_string(), text(&ends_on.to_ascii_lowercase()));
        }
        if let Some(limit_ms) = wait.limit_ms {
            facts.fields.insert("limit_ms".to_string(), whole(limit_ms));
        }
        if let Some(deadline_ms) = wait.deadline_ms {
            facts.fields.insert("deadline_ms".to_string(), whole(deadline_ms));
        }
        episodes.insert(zeno_verbs::Episode::Wait, facts);
    }
    if let Some(orphan) = &pane.record.orphan {
        let mut facts = numbered(orphan.number);
        facts.fields.insert("parent".to_string(), text(&orphan.parent));
        facts.fields.insert("kept".to_string(), Scalar::Bool(orphan.kept));
        facts.fields.insert("parent_closing".to_string(), whole(orphan.parent_closing));
        if let Some(label) = &orphan.parent_label {
            facts.fields.insert("parent_label".to_string(), text(label));
        }
        episodes.insert(zeno_verbs::Episode::Orphan, facts);
    }
    if let Some(turn) = &pane.record.turn {
        let mut facts = numbered(turn.number);
        let by = turn.by().as_str_name().trim_start_matches("BY_");
        facts.fields.insert("by".to_string(), text(&by.to_ascii_lowercase()));
        episodes.insert(zeno_verbs::Episode::Turn, facts);
    }
    if let Some(unread) = &pane.record.unread_input {
        let mut facts = numbered(unread.number);
        facts.fields.insert("program".to_string(), text(&unread.program));
        facts.fields.insert("pid".to_string(), Scalar::Int(unread.pid.into()));
        episodes.insert(zeno_verbs::Episode::UnreadInput, facts);
    }
    PaneFacts {
        session: pane.record.session.clone(),
        harness: pane.record.harness.clone(),
        parent: pane.record.parent.clone(),
        state: Some(pane.state_word()),
        compacting_itself: pane.record.compacting_itself,
        context_generation: Some(pane.record.context_generation),
        episodes,
    }
}

/// What the turn a typed line starts is attributed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnBy {
    Message,
    /// A line nobody waits on an answer to.
    Chore,
}

/// Why a request was not taken, as the word a plugin's call returns after `nil`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub reason: &'static str,
}

impl Refused {
    pub fn because(reason: &'static str) -> Refused {
        Refused { reason }
    }
}

/// Something a plugin makes visible outside itself that is not a request to act.
#[derive(Clone, Debug, PartialEq)]
pub enum Publication {
    Event {
        namespace: String,
        name: String,
        pane: Option<String>,
        value: Json,
        at_ms: u64,
    },
    /// `set_record` and `delete_record`. No value deletes the record.
    Record {
        namespace: String,
        key: String,
        pane: Option<String>,
        value: Option<Json>,
        durable: bool,
        set_at_ms: u64,
    },
    /// `pane:decorate` and `pane:undecorate`. No decoration removes it.
    Decoration {
        pane: String,
        key: String,
        decoration: Option<Decoration>,
    },
    /// `pane:tag` and `pane:untag`.
    Tag {
        pane: String,
        name: String,
        on: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordPane {
    Open,
    Closed,
    Forgotten,
}

/// One thing a plugin draws on a pane's row or header (section 12.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decoration {
    pub kind: DecorationKind,
    pub text: String,
    pub tone: Tone,
    /// A terminal hue name or lowercase `#rrggbb`, drawn in place of the tone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub progress_percent: Option<u8>,
}

words!(
    DecorationKind { Badge => "badge", Subtitle => "subtitle", Status => "status" }
);

words!(
    /// How a decoration should read. The shell maps it to its own colors.
    Tone { Neutral => "neutral", Info => "info", Ok => "ok", Warn => "warn", Error => "error" }
);

impl DecorationKind {
    /// The longest text the shell draws for this kind, in characters.
    pub fn longest(self) -> usize {
        match self {
            DecorationKind::Badge => 24,
            DecorationKind::Subtitle => 120,
            DecorationKind::Status => 48,
        }
    }
}

/// The limits on what a plugin publishes (sections 12.3 and 14.3). The sizes are checked here,
/// so a test's host and a daemon's refuse the same things. The counts need what the host holds,
/// and each host checks them against these numbers.
pub mod caps {
    use std::time::Duration;

    use super::{Json, Publication, Refused};

    pub const RECORD_VALUE_BYTES: usize = 16 * 1024;
    pub const RECORDS_PER_PLUGIN: usize = 256;
    pub const RECORD_BYTES_PER_PLUGIN: usize = 256 * 1024;
    pub const RECORD_BYTES_PER_DAEMON: usize = 2 * 1024 * 1024;
    pub const EVENT_PAYLOAD_BYTES: usize = 16 * 1024;
    pub const DECORATIONS_PER_PLUGIN_PER_PANE: usize = 4;
    pub const DECORATIONS_PER_PANE: usize = 12;
    pub const TAGS_PER_PLUGIN_PER_PANE: usize = 8;
    pub const TAGS_PER_PANE: usize = 32;
    pub const INTENTS_WAITING_PER_PLUGIN: usize = 256;

    /// Refuses another tag on a pane that holds `own` of the plugin's and `all` of everybody's.
    pub fn check_tags(own: usize, all: usize) -> Result<(), Refused> {
        if own >= TAGS_PER_PLUGIN_PER_PANE || all >= TAGS_PER_PANE {
            return Err(Refused::because("too_many_tags"));
        }
        Ok(())
    }

    pub fn check_record_usage(count: usize, size_bytes: usize) -> Result<(), Refused> {
        if count > RECORDS_PER_PLUGIN {
            return Err(Refused::because("too_many_records"));
        }
        if size_bytes > RECORD_BYTES_PER_PLUGIN {
            return Err(Refused::because("records_full"));
        }
        Ok(())
    }

    pub fn record_bytes(
        plugin: &str,
        namespace: &str,
        key: &str,
        pane: Option<&str>,
        json_bytes: usize,
    ) -> usize {
        // Leave room for the source, timestamp and protobuf field headers.
        128 + plugin.len() + namespace.len() + key.len() + pane.map_or(0, str::len) + json_bytes
    }

    #[derive(Debug, Default)]
    pub struct PublicationRate {
        records: Bucket,
        events: Bucket,
    }

    impl PublicationRate {
        pub fn take(&mut self, event: bool, now: Duration) -> Result<(), Refused> {
            let bucket = if event { &mut self.events } else { &mut self.records };
            bucket.take(now)
        }
    }

    #[derive(Debug)]
    struct Bucket {
        credit_ns: u128,
        last: Duration,
    }

    const TOKEN_NS: u128 = 1_000_000_000;
    const BURST_NS: u128 = 40 * TOKEN_NS;

    impl Default for Bucket {
        fn default() -> Self {
            Self { credit_ns: BURST_NS, last: Duration::ZERO }
        }
    }

    impl Bucket {
        fn take(&mut self, now: Duration) -> Result<(), Refused> {
            self.credit_ns =
                (self.credit_ns + 20 * now.saturating_sub(self.last).as_nanos()).min(BURST_NS);
            self.last = now;
            if self.credit_ns < TOKEN_NS {
                return Err(Refused::because("rate_limited"));
            }
            self.credit_ns -= TOKEN_NS;
            Ok(())
        }
    }

    pub fn bytes(value: &Json) -> usize {
        serde_json::to_vec(value).map_or(usize::MAX, |encoded| encoded.len())
    }

    /// Refuses a publication that is too large in itself, whatever else the host holds.
    pub fn check(publication: &Publication) -> Result<(), Refused> {
        match publication {
            Publication::Event { value, .. } if bytes(value) > EVENT_PAYLOAD_BYTES => {
                Err(Refused::because("event_too_large"))
            }
            Publication::Record { value: Some(value), .. } if bytes(value) > RECORD_VALUE_BYTES => {
                Err(Refused::because("record_too_large"))
            }
            Publication::Decoration { decoration: Some(decoration), .. }
                if decoration.text.chars().any(char::is_control) =>
            {
                Err(Refused::because("decoration_contains_control_characters"))
            }
            Publication::Decoration { decoration: Some(decoration), .. }
                if decoration.text.chars().count() > decoration.kind.longest() =>
            {
                Err(Refused::because("decoration_too_long"))
            }
            _ => Ok(()),
        }
    }
}

/// The pane fields that select its scoped settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanePlacement {
    pub pane: String,
    pub harness: Option<String>,
    pub directory: String,
}

impl From<&zeno_api::Pane> for PanePlacement {
    fn from(pane: &zeno_api::Pane) -> Self {
        Self {
            pane: pane.pane.clone(),
            harness: pane.harness.clone(),
            directory: pane.directory.clone(),
        }
    }
}

impl From<&zeno_api::ReopenablePane> for PanePlacement {
    fn from(pane: &zeno_api::ReopenablePane) -> Self {
        Self {
            pane: pane.pane.clone(),
            harness: pane.harness.clone(),
            directory: pane.directory.clone(),
        }
    }
}

/// Every plugin's settings, as the host resolved them (section 13).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub plugins: BTreeMap<String, PluginSettings>,
    /// The pane placements used to resolve scoped settings, when the host has such settings.
    pub pane_placements: Option<Arc<BTreeMap<String, PanePlacement>>>,
    pub enablement_only: BTreeSet<String>,
}

impl Settings {
    /// Keeps the one setting a built-in shares with the replacement that was left out.
    pub fn keep_only_enablement(&mut self, name: &str) {
        self.enablement_only.insert(name.to_string());
        if let Some(settings) = self.plugins.get_mut(name) {
            retain_enablement(&mut settings.root);
            for table in settings.panes.values_mut() {
                retain_enablement(table);
            }
        }
    }

    pub(crate) fn filter_linked_settings(&self, tables: &mut BTreeMap<String, JsonMap>) {
        for name in &self.enablement_only {
            if let Some(table) = tables.get_mut(name) {
                retain_enablement(table);
            }
        }
    }
}

fn retain_enablement(table: &mut JsonMap) {
    table.retain(|key, _| key == "enabled");
}

/// One plugin's settings: the values at the root, and the values that differ for a pane.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginSettings {
    pub root: JsonMap,
    /// By pane id. A pane's table holds only the keys that resolve differently for it.
    pub panes: BTreeMap<String, JsonMap>,
}

#[cfg(test)]
mod tests {
    use zeno_verbs::Want;

    use super::*;

    #[test]
    fn a_plugin_name_is_lowercase_and_short() {
        assert!(PluginId::new("compaction").is_ok());
        assert!(PluginId::new("a_2").is_ok());
        for wrong in ["", "Compaction", "2fast", "has-dash", "has.dot", &"a".repeat(33)] {
            assert!(PluginId::new(wrong).is_err(), "{wrong:?} was taken as a name");
        }
    }

    #[test]
    fn a_fake_clock_moves_both_readings_together() {
        let clock = FakeClock::new();
        clock.advance(Duration::from_millis(1500));
        assert_eq!(clock.now_ms(), FakeClock::START_MS + 1500);
        assert_eq!(clock.monotonic(), Duration::from_millis(1500));
    }

    #[test]
    fn an_intent_describes_itself_as_the_call_that_made_it() {
        let intent = Intent::Compact {
            pane: "p1".into(),
            focus: None,
            then: Some("carry on".into()),
            guards: Guards {
                expect: Expect {
                    session: Some(Want::Is("s1".into())),
                    context_generation: Some(Want::Is(4)),
                    ..Expect::default()
                },
                unless: vec![Unless::Pending],
                give_up_after_ms: None,
            },
        };
        let described = Json::Object(intent.described());
        assert_eq!(
            described,
            serde_json::json!({
                "intent": "compact", "pane": "p1", "then_prompt": "carry on",
                "expect": { "session": { "is": "s1" }, "context_generation": { "is": 4 } },
                "unless": ["pending"],
            })
        );
        let unguarded = Intent::Clear { pane: "p1".into(), then: None, guards: Guards::default() };
        assert_eq!(
            Json::Object(unguarded.described()),
            serde_json::json!({ "intent": "clear", "pane": "p1" })
        );
        let named = |intent: Intent| intent.described()["intent"].clone();
        let (pane, guards) = (|| "p1".to_string(), Guards::default);
        assert_eq!(named(Intent::Seen { pane: pane(), seen: true, guards: guards() }), "mark_seen");
        assert_eq!(
            named(Intent::Seen { pane: pane(), seen: false, guards: guards() }),
            "mark_unread"
        );
        assert_eq!(named(Intent::Hidden { pane: pane(), hidden: true, guards: guards() }), "hide");
        assert_eq!(named(Intent::Hidden { pane: pane(), hidden: false, guards: guards() }), "show");
    }

    #[test]
    fn every_kind_parses_back_from_its_name() {
        for kind in Kind::NAMED {
            assert_eq!(Kind::parse(kind.name()), Some(*kind));
        }
        assert_eq!(Kind::parse("plugin.wake.fired"), Some(Kind::Plugin));
        assert_eq!(Kind::parse("pane.exploded"), None);
    }
}

#[cfg(test)]
mod clocks {
    use super::*;

    /// Time a thread spends asleep is not CPU time, so a handler waiting on the machine is not
    /// charged for it.
    #[test]
    fn a_sleeping_thread_spends_no_cpu_time() {
        let clock = SystemClock::new();
        let (cpu, wall) = (clock.thread_cpu(), clock.monotonic());
        std::thread::sleep(Duration::from_millis(300));
        assert!(clock.monotonic().saturating_sub(wall) >= Duration::from_millis(300));
        assert!(clock.thread_cpu().saturating_sub(cpu) < Duration::from_millis(100));
    }

    #[test]
    fn a_fake_wait_moves_the_clocks_but_not_cpu_time() {
        let clock = FakeClock::new();
        clock.advance(Duration::from_millis(10));
        clock.wait(Duration::from_millis(300));
        assert_eq!(clock.monotonic(), Duration::from_millis(310));
        assert_eq!(clock.thread_cpu(), Duration::from_millis(10));
    }
}
