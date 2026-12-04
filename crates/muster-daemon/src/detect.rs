//! Agent detection in each pane (MIP-3 section 8): muster-detect, driven by the pane's reader.
//!
//! The reader owns its pane's [`Detection`] and ticks it on the poll's timeout, so detection
//! needs no thread of its own. A tick reads the pane's terminal under the pane's lock a piece at
//! a time and probes processes with no lock held. What it publishes goes to the publisher, like
//! every other report, so the reader never waits on the session.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto as proto;
use muster_detect::{
    Agent, Carried, CarriedReport, Detector, Drift, Manifests, Pane, Progress, Publication, State,
    StateSource, System, Warning,
};

use crate::pane::PaneIo;

/// The manifests every pane is detected by: built in, sent by the app, and a person's overrides.
#[derive(Debug)]
pub(crate) struct Detecting {
    /// None until the first load lands.
    in_use: Mutex<Option<InUse>>,
    /// Told when `in_use` first holds some, for a reader that cannot go on without them.
    loaded: Condvar,
    /// `~/.muster/agent-detection/`, read again whenever the manifests are.
    overrides: Option<PathBuf>,
}

/// The manifests in use, what their load ignored, and the override directory they were read from.
#[derive(Debug)]
struct InUse {
    manifests: Arc<Manifests>,
    ignored: Arc<[Warning]>,
    overrides: Option<Fingerprint>,
}

/// Manifests from [`Detecting::load`], with the override directory they read: none when it
/// changed while they were loading, so what they read is not known.
#[derive(Debug)]
pub(crate) struct Loaded {
    manifests: Manifests,
    ignored: Vec<Warning>,
    overrides: Option<Fingerprint>,
}

impl From<Loaded> for InUse {
    fn from(loaded: Loaded) -> InUse {
        InUse {
            manifests: Arc::new(loaded.manifests),
            ignored: loaded.ignored.into(),
            overrides: loaded.overrides,
        }
    }
}

impl Detecting {
    /// Starts loading the manifests on a thread of their own. Compiling every manifest's
    /// patterns takes tens of milliseconds, which a daemon's first answer must not wait for;
    /// until they land, panes simply are not detected yet.
    pub(crate) fn start(overrides: Option<PathBuf>) -> Arc<Detecting> {
        let detecting =
            Arc::new(Detecting { in_use: Mutex::new(None), loaded: Condvar::new(), overrides });
        let loading = Arc::clone(&detecting);
        let started =
            std::thread::Builder::new().name("detect load".to_string()).spawn(move || {
                let loaded = load(&[], loading.overrides.as_deref());
                // An app's manifests that arrived first include these, and win.
                poison::lock(&loading.in_use, "daemon.detect.manifests")
                    .get_or_insert_with(|| loaded.into());
                loading.loaded.notify_all();
            });
        if let Err(error) = started {
            log::error(
                "daemon.detect.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "no pane's agent is detected until the app sends its manifests",
                    "check" => "whether the daemon is out of threads",
                },
            );
        }
        detecting
    }

    pub(crate) fn manifests(&self) -> Option<Arc<Manifests>> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().map(|in_use| Arc::clone(&in_use.manifests))
    }

    /// The manifests in use and what the load that put them in use ignored; none until the first
    /// load lands.
    pub(crate) fn listing(&self) -> Option<(Arc<Manifests>, Arc<[Warning]>)> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().map(|in_use| (Arc::clone(&in_use.manifests), Arc::clone(&in_use.ignored)))
    }

    /// Where a person's overrides are read from, when this daemon has a home to read them from.
    pub(crate) fn overrides_directory(&self) -> Option<&std::path::Path> {
        self.overrides.as_deref()
    }

    /// [`Detecting::manifests`], waiting up to `patience` for the first load. For a reader whose
    /// answer is wrong rather than late without them: a report taken before they land is
    /// attributed to nothing, which a pane with no agent detected yet accepts.
    pub(crate) fn manifests_within(&self, patience: Duration) -> Option<Arc<Manifests>> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        let (in_use, _) = poison::recover(
            self.loaded.wait_timeout_while(in_use, patience, |in_use| in_use.is_none()),
            "daemon.detect.manifests",
        );
        in_use.as_ref().map(|in_use| Arc::clone(&in_use.manifests))
    }

    /// Compiles the manifests again, with the app's. Tens of milliseconds, and it reads the
    /// override directory, which can be on a mount that hangs: never done under the session
    /// lock.
    pub(crate) fn load(&self, app: &[(String, String)]) -> Loaded {
        load(app, self.overrides.as_deref())
    }

    /// Puts manifests from [`Detecting::load`] in use, and returns the agents whose manifest
    /// changed: only their panes need detecting afresh.
    ///
    /// Put in use even when no manifest's text changed, since where each came from and what the
    /// load ignored may have: an override saved with the very text it replaces is in use as the
    /// override from then on.
    pub(crate) fn adopt(&self, loaded: Loaded) -> Vec<Agent> {
        let mut in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        let changed = match in_use.as_ref() {
            // Before the first load, nothing has been detected by anything.
            None => Vec::new(),
            Some(current) => loaded.manifests.changed_since(&current.manifests),
        };
        *in_use = Some(loaded.into());
        self.loaded.notify_all();
        changed
    }

    /// Whether the override directory holds something other than what the manifests in use
    /// were read from, or what they read is not known. Compared with that rather than with the
    /// last look, since a load can read the directory between two looks: a file saved and
    /// deleted again between them would be a change neither look saw, leaving the deleted
    /// manifest in use. False until the first load lands, which reads the directory itself.
    fn overrides_moved(&self) -> bool {
        let Some(overrides) = &self.overrides else { return false };
        // Read with no lock held: the directory can sit on a mount that hangs.
        let now = fingerprint(overrides);
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().is_some_and(|in_use| in_use.overrides.as_ref() != Some(&now))
    }
}

impl Detecting {
    /// What `ReadHarnesses` answers: the manifests in use, by id, and what their load ignored.
    pub(crate) fn harnesses(&self) -> proto::Harnesses {
        let overrides =
            self.overrides_directory().map(|dir| dir.display().to_string()).unwrap_or_default();
        let Some((manifests, ignored)) = self.listing() else {
            return proto::Harnesses { loaded: false, overrides, ..Default::default() };
        };
        let manifests = manifests
            .listing()
            .into_iter()
            .map(|listed| {
                let (source, origin) = source_of(&listed.source);
                let (adapter, adapter_directory) = listed.adapter.unwrap_or_default();
                proto::LoadedManifest {
                    id: listed.agent.id().to_string(),
                    source: source.into(),
                    origin,
                    version: listed.version.unwrap_or_default(),
                    min_engine_version: listed.min_engine,
                    aliases: listed.aliases,
                    adapter,
                    adapter_directory: adapter_directory
                        .map(|dir| dir.display().to_string())
                        .unwrap_or_default(),
                    shadowed: listed
                        .shadowed
                        .iter()
                        .map(|shadowed| {
                            let (source, origin) = source_of(shadowed);
                            proto::ManifestOrigin { source: source.into(), origin }
                        })
                        .collect(),
                }
            })
            .collect();
        let problem = |warning: &Warning| {
            let (source, origin) = source_of(&warning.source);
            proto::IgnoredManifest {
                source: source.into(),
                origin,
                problem: warning.problem.clone(),
            }
        };
        proto::Harnesses {
            loaded: true,
            engine: muster_detect::ENGINE_VERSION,
            overrides,
            manifests,
            ignored: ignored.iter().filter(|warning| !warning.loaded).map(problem).collect(),
            warnings: ignored.iter().filter(|warning| warning.loaded).map(problem).collect(),
            ..Default::default()
        }
    }
}

fn source_of(source: &muster_detect::Source) -> (proto::ManifestSource, String) {
    match source {
        muster_detect::Source::BuiltIn => (proto::ManifestSource::BuiltIn, String::new()),
        muster_detect::Source::App(name) => (proto::ManifestSource::App, name.clone()),
        muster_detect::Source::Shipped(path) => {
            (proto::ManifestSource::Shipped, path.display().to_string())
        }
        muster_detect::Source::Directory(path) => {
            (proto::ManifestSource::Directory, path.display().to_string())
        }
        muster_detect::Source::Override(path) => {
            (proto::ManifestSource::Override, path.display().to_string())
        }
    }
}

/// How often the override directory is looked at for a change.
///
/// A person saving an override expects it to apply about as soon as Muster's own config does,
/// and a look is a handful of `stat`s on one thread, so a couple of seconds costs nothing worth
/// counting and needs no file-watching API on either platform the daemon runs on.
const OVERRIDES_LOOK: Duration = Duration::from_secs(2);

/// A debug build's [`OVERRIDES_LOOK`] in milliseconds, when set, so a test need not wait for it.
const OVERRIDES_LOOK_SAID: &str = "MUSTER_DAEMON_OVERRIDES_LOOK_MS";

fn overrides_look() -> Duration {
    if cfg!(debug_assertions)
        && let Ok(said) = std::env::var(OVERRIDES_LOOK_SAID)
        && let Ok(millis) = said.trim().parse::<u64>()
    {
        return Duration::from_millis(millis);
    }
    OVERRIDES_LOOK
}

/// A debug build's [`Detector::SCREEN_WAIT`] in milliseconds, when set, so a test need not wait
/// ten minutes for a wait read off the screen to run out.
const SCREEN_WAIT_SAID: &str = "MUSTER_DAEMON_SCREEN_WAIT_MS";

fn screen_wait() -> Duration {
    if cfg!(debug_assertions)
        && let Ok(said) = std::env::var(SCREEN_WAIT_SAID)
        && let Ok(millis) = said.trim().parse::<u64>()
    {
        return Duration::from_millis(millis);
    }
    Detector::SCREEN_WAIT
}

/// What the override directory holds, as far as telling a change goes: each manifest's name,
/// size and when it was last written. Empty for a directory that is not there.
type Fingerprint = Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)>;

fn fingerprint(overrides: &std::path::Path) -> Fingerprint {
    let Ok(entries) = std::fs::read_dir(overrides) else { return Vec::new() };
    let mut seen: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "toml"))
        .map(|entry| {
            let metadata = entry.metadata().ok();
            (
                entry.file_name(),
                metadata.as_ref().map_or(0, std::fs::Metadata::len),
                metadata.and_then(|metadata| metadata.modified().ok()),
            )
        })
        .collect();
    seen.sort();
    seen
}

/// Looks at a person's override directory every [`OVERRIDES_LOOK`], and calls `changed` when what
/// it holds differs from what the manifests in use were read from, which loading them again puts
/// right. On a thread of its own, never joined: the directory can sit on a mount that hangs, and a
/// look that hangs costs only this thread. Ends once `stopped` says so. Nothing to look at for a
/// daemon with no override directory.
pub(crate) fn watch_overrides(
    detecting: Arc<Detecting>,
    stopped: impl Fn() -> bool + Send + 'static,
    changed: impl Fn() + Send + 'static,
) {
    let Some(overrides) = detecting.overrides.clone() else { return };
    let watching =
        std::thread::Builder::new().name("detect overrides".to_string()).spawn(move || {
            let look = overrides_look();
            loop {
                std::thread::sleep(look);
                if stopped() {
                    return;
                }
                if detecting.overrides_moved() {
                    log::info(
                        "daemon.detect.overrides_changed",
                        fields! { "directory" => overrides.display() },
                    );
                    changed();
                }
            }
        });
    if let Err(error) = watching {
        log::warn(
            "daemon.detect.overrides_unwatched",
            fields! {
                "error" => error,
                "impact" => "an override saved while this daemon runs applies only when the app \
                             next connects",
                "check" => "whether the daemon is out of threads",
            },
        );
    }
}

fn load(app: &[(String, String)], overrides: Option<&std::path::Path>) -> Loaded {
    let started = Instant::now();
    // The directory is read at the end of a load that compiles every built-in manifest first,
    // which can take long enough under load for a file to be saved meanwhile. So it is looked at
    // on both sides of the load, and a load it changed during reads as unknown, which the next
    // look loads again.
    let before = overrides.map(fingerprint).unwrap_or_default();
    let (manifests, warnings) =
        Manifests::load(&muster_detect::Sources { app, overrides, ..Default::default() });
    let after = overrides.map(fingerprint).unwrap_or_default();
    let seen = (before == after).then_some(after);
    for warning in &warnings {
        // A warning's text already says what it costs and what to do.
        log::warn("daemon.detect.manifest_ignored", fields! { "warning" => warning });
    }
    log::info(
        "daemon.detect.loaded",
        fields! {
            "from_app" => app.len(),
            "ignored" => warnings.len(),
            "ms" => started.elapsed().as_millis(),
        },
    );
    Loaded { manifests, ignored: warnings, overrides: seen }
}

/// One pane's detection, owned by its reader.
#[derive(Debug)]
pub(crate) struct Detection {
    detector: Detector,
    /// OSC 9 progress, which manifests match as the program wrote it: the terminal hands it on
    /// parsed, so the reader scans the raw output for it too.
    progress: Progress,
    due: Instant,
    /// Whether a Return or Esc left its dialog unchanged since the last publication.
    key_ignored: bool,
    /// Whether the last publication came after such a key.
    published_after_ignored_key: bool,
}

impl Detection {
    pub(crate) fn image_paste_ready(&self) -> bool {
        self.detector.image_paste_ready()
    }

    /// The agent detection found in the pane, the group it was found in and the process it was
    /// found as, the hint that names it included.
    pub(crate) fn agent_found(&self) -> Option<(&Agent, u32, u32)> {
        let agent = self.detector.agent()?;
        Some((agent, self.detector.agent_group()?, self.detector.agent_pid()?))
    }
    /// Detection for a pane whose shell is `shell`, when this daemon started one.
    pub(crate) fn new(shell: Option<i32>, now: Instant) -> Detection {
        let shell = shell.and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let mut detector = Detector::new(shell, now);
        detector.limit_waits(screen_wait());
        Detection {
            detector,
            progress: Progress::default(),
            due: now + Detector::FIRST_TICK,
            key_ignored: false,
            published_after_ignored_key: false,
        }
    }

    /// Where this pane's detection stands, for the daemon it is handed to.
    pub(crate) fn carried(&self, now: Instant) -> proto::handoff::Detection {
        let carried = self.detector.carried(now);
        let millis = |at: Duration| u32::try_from(at.as_millis()).unwrap_or(u32::MAX);
        let (emitted_agent, emitted_state) =
            carried.emitted.as_ref().map_or((None, proto::AgentState::Unknown), recorded);
        let (concluded_agent, concluded_state) =
            carried.concluded.as_ref().map_or((None, proto::AgentState::Unknown), recorded);
        let report = carried.report.as_ref();
        let pending = carried.pending.as_ref();
        proto::handoff::Detection {
            agent: carried.agent.as_ref().map(|agent| agent.id().to_string()),
            misses: carried.misses.into(),
            state: agent_state(carried.state).into(),
            visible: carried.visible,
            emitted: carried.emitted.is_some(),
            emitted_agent,
            emitted_state: emitted_state.into(),
            grace_left_ms: carried.grace_left.map(millis),
            idle_seen_ms_ago: carried.idle_seen_ago.map(millis),
            idle_confirmations: carried.idle_confirmations.into(),
            foreground_group: carried.foreground_group,
            probed: carried.probed,
            shell_clear_pending: carried.shell_clear_pending,
            shell_exit_reported: carried.shell_exit_reported,
            title_pending: carried.title_pending,
            progress: self.progress.get().to_string(),
            concluded: carried.concluded.is_some(),
            concluded_agent,
            concluded_state: concluded_state.into(),
            report_agent: report.map(|report| report.agent.id().to_string()),
            report_state: report
                .map_or(proto::AgentState::Unknown, |report| agent_state(report.state))
                .into(),
            report_ms_ago: report.map_or(0, |report| millis(report.ago)),
            report_confirmed: report.is_some_and(|report| report.confirmed),
            output_ms_ago: carried.output_ago.map(millis),
            emitted_reported: carried.emitted.as_ref().is_some_and(|emitted| emitted.reported),
            emitted_unreadable: carried.emitted.as_ref().is_some_and(|emitted| emitted.unreadable),
            rules_idle_ms_ago: carried.drift.rules_idle_ago.map(millis),
            unmatched_ms_ago: carried.drift.unmatched_ago.map(millis),
            working_ms_ago: carried.drift.working_ago.map(millis),
            active_ms_ago: carried.drift.active_ago.iter().copied().map(millis).collect(),
            blocker_ms_ago: carried.blocker_ago.map(millis),
            pending_agent: pending.map(|pending| pending.agent.id().to_string()),
            pending_state: pending
                .map_or(proto::AgentState::Unknown, |pending| agent_state(pending.state))
                .into(),
            pending_ms_ago: pending.map_or(0, |pending| millis(pending.ago)),
            emitted_source: carried
                .emitted
                .as_ref()
                .map_or(0, |said| state_source(said.source).into()),
            concluded_source: carried
                .concluded
                .as_ref()
                .map_or(0, |said| state_source(said.source).into()),
        }
    }

    /// Detection going on from where the daemon that handed the pane over left it.
    /// `title_writes` is the pane's count in this daemon.
    pub(crate) fn resumed(
        shell: Option<i32>,
        carried: &proto::handoff::Detection,
        now: Instant,
        title_writes: u64,
    ) -> Detection {
        let shell = shell.and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let millis = |ms: u32| Duration::from_millis(ms.into());
        let emitted = carried.emitted.then(|| Publication {
            agent: carried.emitted_agent.as_deref().map(Agent::new),
            state: state_of(carried.emitted_state()),
            source: state_source_of(carried.emitted_source(), carried.emitted_reported),
            reported: carried.emitted_reported,
            unreadable: carried.emitted_unreadable,
            waiting: None,
            prompt_covered_by: None,
            answering: false,
        });
        let concluded = carried.concluded.then(|| Publication {
            agent: carried.concluded_agent.as_deref().map(Agent::new),
            state: state_of(carried.concluded_state()),
            source: state_source_of(carried.concluded_source(), false),
            reported: false,
            unreadable: false,
            waiting: None,
            prompt_covered_by: None,
            answering: false,
        });
        let report = carried.report_agent.as_deref().map(|agent| CarriedReport {
            agent: Agent::new(agent),
            state: state_of(carried.report_state()),
            ago: millis(carried.report_ms_ago),
            confirmed: carried.report_confirmed,
        });
        let pending = carried.pending_agent.as_deref().map(|agent| CarriedReport {
            agent: Agent::new(agent),
            state: state_of(carried.pending_state()),
            ago: millis(carried.pending_ms_ago),
            confirmed: false,
        });
        let carried_here = Carried {
            agent: carried.agent.as_deref().map(Agent::new),
            misses: u8::try_from(carried.misses).unwrap_or(u8::MAX),
            state: state_of(carried.state()),
            visible: carried.visible,
            emitted,
            grace_left: carried.grace_left_ms.map(millis),
            idle_seen_ago: carried.idle_seen_ms_ago.map(millis),
            idle_confirmations: u8::try_from(carried.idle_confirmations).unwrap_or(u8::MAX),
            foreground_group: carried.foreground_group,
            probed: carried.probed,
            shell_clear_pending: carried.shell_clear_pending,
            shell_exit_reported: carried.shell_exit_reported,
            title_pending: carried.title_pending,
            concluded,
            report,
            pending,
            output_ago: carried.output_ms_ago.map(millis),
            drift: Drift {
                rules_idle_ago: carried.rules_idle_ms_ago.map(millis),
                unmatched_ago: carried.unmatched_ms_ago.map(millis),
                working_ago: carried.working_ms_ago.map(millis),
                active_ago: carried.active_ms_ago.iter().copied().map(millis).collect(),
            },
            blocker_ago: carried.blocker_ms_ago.map(millis),
        };
        let mut progress = Progress::default();
        if !carried.progress.is_empty() {
            progress.observe(format!("\x1b]9;{}\x07", carried.progress).as_bytes());
        }
        let mut detector = Detector::resumed(shell, carried_here, now, title_writes);
        detector.limit_waits(screen_wait());
        Detection {
            detector,
            progress,
            due: now + Detector::FIRST_TICK,
            key_ignored: false,
            published_after_ignored_key: false,
        }
    }

    /// What the pane's agent says about its own state, ticked on at once.
    pub(crate) fn report(&mut self, agent: &str, state: State, now: Instant) {
        self.detector.report(Agent::new(agent), state, now);
        self.due = now;
    }

    /// A Return or Esc somebody typed, ticked on at once: at a dialog the pane reads as blocked,
    /// it reads working from now until the screen shows what came of it.
    pub(crate) fn answered(&mut self, now: Instant) {
        self.detector.answered(now);
        self.due = now;
    }

    /// Every chunk of the pane's output, in order.
    pub(crate) fn observe(&mut self, bytes: &[u8], resume: impl FnMut(&[u8])) {
        self.progress.observe_with_resume(bytes, resume);
    }

    pub(crate) fn osc_framing(&self) -> Vec<u8> {
        self.progress.framing()
    }

    pub(crate) fn restore_osc_framing(&mut self, framing: &[u8]) {
        self.progress.restore_framing(framing);
    }

    /// Whether what the last tick published came after a Return or Esc left its dialog
    /// unchanged, so that blocked is that dialog again.
    pub(crate) fn published_after_ignored_key(&self) -> bool {
        self.published_after_ignored_key
    }

    /// When the next tick is due.
    pub(crate) fn due(&self) -> Instant {
        self.due
    }

    /// Detects, and says what to publish if anything changed.
    pub(crate) fn tick(
        &mut self,
        io: &PaneIo,
        detecting: &Detecting,
        now: Instant,
        foreground_group: Option<i32>,
    ) -> Option<Publication> {
        // Taken before the manifests are read, so a reset asked for by a reload runs against
        // the manifests that reload put in use, never the ones it replaced.
        let reset = io.take_detection_reset();
        let Some(manifests) = detecting.manifests() else {
            // Nothing has been detected yet, so a reset has nothing to undo.
            self.due = now + Detector::FIRST_TICK;
            return None;
        };
        if reset {
            self.detector.reset();
        }
        let mut observed = Observed { io, progress: &mut self.progress, foreground_group };
        let tick = self.detector.tick(now, &mut observed, &System, &manifests);
        io.set_agent_group(self.detector.agent_group());
        io.set_agent_pid(self.detector.agent_pid());
        self.due = now + tick.next;
        self.key_ignored |= tick.key_ignored.is_some();
        self.published_after_ignored_key =
            tick.publication.is_some() && std::mem::take(&mut self.key_ignored);
        if let Some(ignored) = tick.key_ignored {
            let blocked_for = ignored
                .blocked_for
                .map_or_else(|| "unknown".to_string(), |blocked| blocked.as_millis().to_string());
            log::warn(
                "daemon.pane.key_ignored",
                fields! {
                    "serial" => io.serial,
                    "agent" => self.detector.agent().map_or_else(String::new, |agent| agent.id().to_string()),
                    "blocked_for_ms" => blocked_for,
                    "impact" => "a Return or Esc typed at the pane's dialog left it unchanged, so \
                                 the dialog is still waiting; whoever sent the key may believe \
                                 it was answered",
                    "check" => "how soon after the pane read blocked the key came \
                                (blocked_for_ms): a harness can draw a dialog before it takes \
                                keys. Send the key again once `muster pane read` shows the \
                                dialog still there",
                },
            );
        }
        tick.publication
    }
}

/// A publication as the pane's record holds it.
pub(crate) fn recorded(publication: &Publication) -> (Option<String>, proto::AgentState) {
    let state = agent_state(publication.state);
    (publication.agent.as_ref().map(|agent| agent.id().to_string()), state)
}

pub(crate) fn state_source(source: StateSource) -> proto::StateSource {
    match source {
        StateSource::Hook => proto::StateSource::Hook,
        StateSource::Screen => proto::StateSource::Screen,
        StateSource::Process => proto::StateSource::Process,
    }
}

fn state_source_of(source: proto::StateSource, reported: bool) -> StateSource {
    match source {
        proto::StateSource::Hook => StateSource::Hook,
        proto::StateSource::Screen => StateSource::Screen,
        _ if reported => StateSource::Hook,
        _ => StateSource::Process,
    }
}

fn agent_state(state: State) -> proto::AgentState {
    match state {
        State::Working => proto::AgentState::Working,
        State::Blocked => proto::AgentState::Blocked,
        State::Idle => proto::AgentState::Idle,
        State::Unknown => proto::AgentState::Unknown,
    }
}

pub(crate) fn state_of(state: proto::AgentState) -> State {
    match state {
        proto::AgentState::Working => State::Working,
        proto::AgentState::Blocked => State::Blocked,
        proto::AgentState::Idle => State::Idle,
        proto::AgentState::Unknown => State::Unknown,
    }
}

/// A pane as detection reads it.
struct Observed<'a> {
    io: &'a PaneIo,
    progress: &'a mut Progress,
    foreground_group: Option<i32>,
}

impl Pane for Observed<'_> {
    fn foreground_group(&self) -> Option<u32> {
        self.foreground_group.and_then(|group| u32::try_from(group).ok())
    }

    fn content_seq(&self) -> u64 {
        self.io.screen().content_seq()
    }

    fn input_at(&self) -> Option<Instant> {
        self.io.input_at()
    }

    fn screen_text(&mut self) -> String {
        let screen = self.io.screen();
        let terminal = screen.terminal();
        terminal.text(0, terminal.rows().saturating_sub(1))
    }

    fn title(&self) -> String {
        self.io.screen().terminal().title()
    }

    fn title_writes(&self) -> u64 {
        self.io.screen().title_writes()
    }

    fn progress(&self) -> String {
        self.progress.get().to_string()
    }

    fn clear_progress(&mut self) {
        self.progress.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field of a pane's detection, none at its default, so a field this daemon drops or
    /// mixes up on its way through reads differently coming back.
    fn handed_over() -> proto::handoff::Detection {
        proto::handoff::Detection {
            agent: Some("claude".to_string()),
            misses: 1,
            state: proto::AgentState::Blocked.into(),
            visible: true,
            emitted: true,
            emitted_agent: Some("claude".to_string()),
            emitted_state: proto::AgentState::Blocked.into(),
            emitted_source: proto::StateSource::Hook.into(),
            grace_left_ms: Some(1200),
            idle_seen_ms_ago: Some(300),
            idle_confirmations: 2,
            foreground_group: Some(4242),
            probed: true,
            shell_clear_pending: true,
            shell_exit_reported: true,
            title_pending: true,
            progress: "4;1;40".to_string(),
            concluded: true,
            concluded_agent: Some("claude".to_string()),
            concluded_state: proto::AgentState::Idle.into(),
            concluded_source: proto::StateSource::Screen.into(),
            report_agent: Some("claude".to_string()),
            report_state: proto::AgentState::Working.into(),
            report_ms_ago: 500,
            output_ms_ago: Some(50),
            emitted_reported: true,
            emitted_unreadable: true,
            rules_idle_ms_ago: Some(40_000),
            unmatched_ms_ago: Some(20_000),
            working_ms_ago: Some(30_000),
            active_ms_ago: vec![2000, 1000],
            report_confirmed: true,
            blocker_ms_ago: Some(3000),
            pending_agent: Some("claude".to_string()),
            pending_state: proto::AgentState::Blocked.into(),
            pending_ms_ago: 300,
        }
    }

    #[test]
    fn a_pane_handed_over_is_handed_on_as_it_came() {
        let now = Instant::now();
        let carried = handed_over();
        let resumed = Detection::resumed(Some(100), &carried, now, 7);
        assert_eq!(resumed.carried(now), carried);
    }

    const SPRITE: &str = r#"
id = "sprite"

[[rules]]
id = "working"
state = "working"
priority = 10
region = "whole_recent"
contains = ["probe-state:working"]
"#;

    /// An override deleted after the manifests in use were read with it is a change, though no
    /// look ever saw it there: a load that reads the directory between two looks is how a
    /// deleted manifest went on detecting its agent.
    #[test]
    fn an_override_deleted_after_the_manifests_read_it_is_a_change() {
        let overrides =
            std::env::temp_dir().join(format!("muster-detect-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&overrides);
        std::fs::create_dir_all(&overrides).unwrap();
        std::fs::write(overrides.join("sprite.toml"), SPRITE).unwrap();
        let detecting = Detecting::start(Some(overrides.clone()));
        let manifests = detecting.manifests_within(Duration::from_secs(30));
        assert!(manifests.expect("the first load").agent_named("sprite").is_some());
        assert!(!detecting.overrides_moved(), "nothing has changed since the load");

        std::fs::remove_file(overrides.join("sprite.toml")).unwrap();
        assert!(detecting.overrides_moved());
        let changed = detecting.adopt(detecting.load(&[]));
        assert_eq!(changed.iter().map(Agent::id).collect::<Vec<_>>(), ["sprite"]);
        assert!(!detecting.overrides_moved(), "the reload read the directory as it is now");

        // A load the directory changed during says nothing of what it read.
        detecting.adopt(Loaded {
            manifests: Manifests::built_in(),
            ignored: Vec::new(),
            overrides: None,
        });
        assert!(detecting.overrides_moved());
        let _ = std::fs::remove_dir_all(&overrides);
    }

    /// A reload that changes only where a manifest came from, or what was ignored, starts no
    /// pane's detection over and is still what the daemon says it has.
    #[test]
    fn a_reload_that_changes_only_sources_and_ignored_files_is_put_in_use() {
        let overrides =
            std::env::temp_dir().join(format!("muster-detect-sources-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&overrides);
        std::fs::create_dir_all(&overrides).unwrap();
        std::fs::write(overrides.join("broken.toml"), "id = ").unwrap();
        let detecting = Detecting::start(Some(overrides.clone()));
        detecting.manifests_within(Duration::from_secs(30)).expect("the first load");
        let (_, ignored) = detecting.listing().unwrap();
        assert_eq!(ignored.len(), 1, "the broken file is kept as ignored");

        let claude = Manifests::built_in_sources()
            .find(|(file, _)| *file == "claude.toml")
            .map(|(_, text)| text)
            .unwrap();
        std::fs::write(overrides.join("claude.toml"), claude).unwrap();
        std::fs::remove_file(overrides.join("broken.toml")).unwrap();
        let changed = detecting.adopt(detecting.load(&[]));
        assert_eq!(changed, [], "the same text detects the same way");
        let (manifests, ignored) = detecting.listing().unwrap();
        assert_eq!(
            manifests.source(&Agent::new("claude")),
            Some(&muster_detect::Source::Override(overrides.join("claude.toml")))
        );
        assert!(ignored.is_empty(), "the file that was ignored is gone: {ignored:?}");
        let _ = std::fs::remove_dir_all(&overrides);
    }
}
