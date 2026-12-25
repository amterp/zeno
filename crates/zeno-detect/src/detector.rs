//! When a pane's agent and state are published: the per-pane detection loop.
//!
//! Ported from herdr v0.8.0 `src/pane.rs` (the detection task and the process-probe
//! scheduling around it) and `src/pane/agent_detection.rs` (Apache-2.0), and changed: it is a
//! synchronous state machine the caller ticks, with the time passed in, rather than a task
//! that sleeps; hook authority, graceful release, the handoff-restored agent and the host
//! theme are gone; a publication is only an agent and a state, emitted when either changes;
//! and the title's reset on an agent change is kept here, counted in the terminal's title writes,
//! since the title lives in the caller's terminal.
//!
//! What the loop is for is flicker. A screen is read a few times a second, and an agent's
//! chrome is not drawn atomically, so a verdict taken at face value would bounce - working,
//! idle for a frame, working again. The rules below are herdr's, each earned by an agent
//! that did that: a new agent gets three seconds before its screen counts; one with an idle
//! rule stays unknown until a rule recognizes it. Working only becomes idle once the idle has
//! held (unless the agent drew its idle chrome), and an agent is only forgotten after six probes
//! in a row fail to find it.

use std::time::{Duration, Instant};

use crate::identify::probe;
use crate::manifest::{Detection, Prompt};
use crate::process::{Processes, homebrew_upgrade};
use crate::{Agent, Input, Manifests, Moment, State, screen_text, title};

pub(crate) mod reporting;

pub use reporting::Drift;
use reporting::Reporting;

const TICK_UNIDENTIFIED: Duration = Duration::from_millis(500);
const TICK_IDENTIFIED: Duration = Duration::from_millis(300);
const PENDING_IDLE_RECHECK: Duration = Duration::from_millis(100);
const PENDING_IDLE_CONFIRMATIONS: u8 = 3;
const PENDING_IDLE_CAP: Duration = Duration::from_millis(700);
const STARTUP_GRACE: Duration = Duration::from_secs(3);

/// How long a dialog answered reads working when its screen never changes: a key the harness
/// never took leaves the dialog where it was, and the pane reads blocked again after this.
const ANSWERED_CAP: Duration = Duration::from_secs(5);

/// The longest a compaction Zeno typed reads working when nothing else ends it: no report from
/// the agent, no context change, and a screen the rules never read as at work. Claude Code
/// compacts a long conversation in a minute or two, so a pane still read this way after ten is
/// more likely one whose compaction was never seen to finish than one still compacting.
const COMPACTION_CAP: Duration = Duration::from_mins(10);

/// How long a pane reads blocked before it is published as blocked. Claude Code 2.1.322's plan
/// dialog ignores a Return written up to about 60 ms after it has finished drawing, and takes one
/// from 100 ms on (corpus/claude-code-2.1.322/dialog-return-timing.txt), so a key sent the moment
/// a pane was published blocked could be lost.
const DIALOG_SETTLE: Duration = Duration::from_millis(300);

const AGENT_MISS_CONFIRMATION_ATTEMPTS: u8 = 6;
const PROCESS_RECHECK_IDENTIFIED: Duration = Duration::from_secs(5);
const PROCESS_RECHECK_MISSING_FOREGROUND_GROUP: Duration = Duration::from_secs(30);
const PROCESS_ACQUISITION_WINDOW: Duration = Duration::from_secs(8);
const PROCESS_ACQUISITION_FAST_WINDOW: Duration = Duration::from_millis(1500);
const PROCESS_ACQUISITION_FAST_RECHECK: Duration = Duration::from_millis(500);
const PROCESS_ACQUISITION_SLOW_RECHECK: Duration = Duration::from_secs(2);
const PROCESS_ACQUISITION_IDLE_RESET: Duration = Duration::from_secs(2);

/// What the detector reads from a pane. The daemon implements it over its terminal and PTY;
/// a test implements it over whatever it likes.
pub trait Pane {
    /// The terminal's foreground process group, or none if the terminal will not say.
    fn foreground_group(&self) -> Option<u32>;

    /// A count that moves whenever the screen may have: for every non-empty read from the PTY,
    /// and for every resize, which rewraps the screen without a byte of output from an agent
    /// that does not redraw on SIGWINCH. An unchanged count lets an idle pane skip its screen
    /// read.
    fn content_seq(&self) -> u64;

    /// When input was last written to the pane - keys, a paste, text a program sent - whose
    /// echo moves the screen without the agent doing anything.
    fn input_at(&self) -> Option<Moment>;

    /// The active screen's rows, as `zeno_vt::Terminal::text(0, rows - 1)` reads them.
    fn screen_text(&mut self) -> String;

    /// The screen as detection reads it, and the same screen with every cell nobody typed
    /// blanked, as [`Manifest::prompt`](crate::Manifest::prompt) takes them. Much slower than
    /// [`Pane::screen_text`], since it reads every cell's style.
    fn drawn_and_typed(&mut self) -> (String, String);

    /// The terminal's title, as the program in the pane last set it.
    fn title(&self) -> String;

    /// How many times a program has set the title (OSC 0 and 2), counting a write that repeats
    /// the title it already had.
    fn title_writes(&self) -> u64;

    /// The last OSC 9 payload (`crate::Progress::get`).
    fn progress(&self) -> String;

    /// A new agent took the pane: forgets the OSC 9 payload (`crate::Progress::clear`), so it
    /// starts without the last one's, and the title stands unread until a program writes
    /// another.
    fn agent_changed(&mut self);
}

/// The outcome of a tick: something to publish, perhaps, and when to tick next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    pub publication: Option<Publication>,
    pub next: Duration,
    pub unreadable_screen: Option<UnreadableScreen>,
    /// A Return or Esc typed at a dialog left the screen unchanged for [`ANSWERED_CAP`]: the
    /// harness never took it.
    pub key_ignored: Option<KeyIgnored>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableScreen {
    pub reason: UnreadableReason,
    pub last_matched_rule: Option<String>,
    pub report: Option<(State, Duration)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadableReason {
    Unmatched,
    IdleAgainstWorking,
}

/// A key a dialog never took ([`Tick::key_ignored`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyIgnored {
    /// How long the pane had been published blocked when the key came. None when this detector
    /// did not see it become blocked: a pane handed over already blocked.
    pub blocked_for: Option<Duration>,
}

/// A pane's agent and its state, published because one of them changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    pub agent: Option<Agent>,
    pub state: State,
    pub source: StateSource,
    /// The state is the agent's own report rather than the screen rules' reading.
    pub reported: bool,
    /// The screen rules have stopped reading this agent's screen ([`reporting`]).
    pub unreadable: bool,
    /// What the agent, idle, is waiting on, when its screen says ([`Detection::waiting`]): its
    /// own work, which wakes it.
    pub waiting: Option<String>,
    pub prompt_covered_by: Option<String>,
    /// Working only because a Return or Esc was typed at the dialog the pane read as blocked,
    /// and the screen has not yet shown what came of it ([`Detector::answered`]).
    pub answering: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateSource {
    Hook,
    Screen,
    Process,
}

impl Publication {
    /// What the screen rules concluded, before any report of the agent's own.
    fn concluded(
        agent: Option<Agent>,
        state: State,
        source: StateSource,
        waiting: Option<String>,
        prompt_covered_by: Option<String>,
    ) -> Publication {
        Publication {
            agent,
            state,
            source,
            reported: false,
            unreadable: false,
            waiting,
            prompt_covered_by,
            answering: false,
        }
    }
}

/// One pane's detection. Tick it `FIRST_TICK` after the pane starts, and then after each
/// tick's `next`.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "herdr's flags, kept as herdr named them so its loop ports as it was"
)]
pub struct Detector {
    shell: u32,
    presence: Presence,
    published: PublishState,
    last_process_check: Instant,
    /// How long an agent goes unlooked for while nothing suggests that it left.
    agent_recheck: Duration,
    last_foreground_group: Option<u32>,
    /// The process group the current agent was last found in, which every process of the agent
    /// shares unless it leaves the group on purpose.
    agent_group: Option<u32>,
    /// The process the current agent was last found as.
    agent_pid: Option<u32>,
    updater_check: Option<UpdaterCheck>,
    has_process_probe: bool,
    acquisition_started_at: Option<Instant>,
    last_content_change_at: Option<Instant>,
    pending_foreground_shell_clear: bool,
    foreground_shell_exit_reported: bool,
    last_detection_text: String,
    image_paste: Option<bool>,
    image_paste_foreground: bool,
    last_screen_scan_content_seq: Option<u64>,
    startup_grace_until: Option<Moment>,
    pending_idle: PendingIdle,
    idle_since: Option<Moment>,
    turn_started_at: Option<Moment>,
    pending_working_since: Option<Moment>,
    /// What the screen said the agent was waiting on when the published state was decided. Apart
    /// from [`PublishState`], since a wait coming or going is published without a change of
    /// state: the prompt box can be drawn a frame before the line saying what still runs.
    waiting: Option<String>,
    prompt_covered_by: Option<String>,
    /// How long a wait the screen shows is published for ([`Detector::SCREEN_WAIT`]).
    wait_limit: Duration,
    /// When the screen began saying what the agent waits on, for as long as it goes on saying it.
    waiting_since: Option<Moment>,
    /// The screen has said what the agent waits on for longer than `wait_limit`, so the wait is
    /// no longer published, until the screen stops saying it.
    waited_out: bool,
    /// How many title writes the pane had seen when the agent last changed. The title reads as
    /// empty until the next write, even one that repeats it: herdr dropped its copy of the title
    /// here and took the next OSC 0 or 2 as it came, and this title is the caller's.
    title_writes_at_change: Option<u64>,
    last_emitted: Option<Publication>,
    /// What the screen rules last concluded, which [`Detector::tick`] publishes unless the
    /// agent's own report outranks it.
    last_concluded: Option<Publication>,
    reporting: Reporting,
    /// A Return or Esc typed at a dialog the pane read as blocked, until its screen shows what
    /// came of it.
    answered: Option<Answered>,
    /// A compaction Zeno typed at the agent's prompt, until it is seen to have run
    /// ([`Detector::compacting`]).
    compaction: Option<Compaction>,
    /// Since when the pane has read blocked without being published as blocked
    /// ([`DIALOG_SETTLE`]).
    unsettled_since: Option<Moment>,
    /// When the pane was last published as blocked, while it still is.
    blocked_at: Option<Moment>,
    /// A reset forgot what was known, so the next tick publishes what it finds, even when it
    /// finds nothing that would count as a change. Otherwise a pane whose agent went with its
    /// manifest would go on showing the old agent's last state.
    owed: bool,
}

impl Detector {
    /// herdr's first tick came 50 ms after the pane started, giving the shell a moment to
    /// become the foreground.
    pub const FIRST_TICK: Duration = Duration::from_millis(50);

    /// How long a wait read off the screen is published for. Claude Code's line at the end of a
    /// turn says `1 shell still running` for as long as the shell lives, so a dev server left
    /// running would otherwise hold its pane waiting, and its finish unmarked, for good. A test
    /// run or a build is almost always done well inside this.
    pub const SCREEN_WAIT: Duration = Duration::from_mins(10);

    /// A detector for the pane whose process is `shell`, created at `machine`.
    pub fn new(shell: u32, machine: Instant) -> Detector {
        Detector {
            shell,
            presence: Presence::default(),
            published: PublishState { state: State::Idle, visible: false },
            last_process_check: machine,
            agent_recheck: PROCESS_RECHECK_IDENTIFIED,
            last_foreground_group: None,
            agent_group: None,
            agent_pid: None,
            updater_check: None,
            has_process_probe: false,
            acquisition_started_at: None,
            last_content_change_at: None,
            pending_foreground_shell_clear: false,
            foreground_shell_exit_reported: false,
            last_detection_text: String::new(),
            image_paste: None,
            image_paste_foreground: false,
            last_screen_scan_content_seq: None,
            startup_grace_until: None,
            pending_idle: PendingIdle::default(),
            idle_since: None,
            turn_started_at: None,
            pending_working_since: None,
            waiting: None,
            prompt_covered_by: None,
            wait_limit: Detector::SCREEN_WAIT,
            waiting_since: None,
            waited_out: false,
            title_writes_at_change: None,
            last_emitted: None,
            last_concluded: None,
            reporting: Reporting::default(),
            answered: None,
            compaction: None,
            unsettled_since: None,
            blocked_at: None,
            owed: false,
        }
    }

    /// Has the pane's agent looked for at least every `agent_recheck`, for a caller that cannot wait
    /// as long as a person can.
    #[must_use]
    pub fn rechecking_every(self, agent_recheck: Duration) -> Detector {
        Detector { agent_recheck, ..self }
    }

    /// Whether an agent found a moment ago is not yet judged by its screen.
    pub fn in_startup_grace(&self) -> bool {
        self.startup_grace_until.is_some()
    }

    /// Starts over, as if the pane had just opened - for when the manifests change and what
    /// was known was known under the old ones. Tick straight after: that tick publishes the
    /// pane's agent and state as they now are, unless they are what was last published.
    pub fn reset(&mut self) {
        self.presence = Presence::default();
        self.published = PublishState { state: State::Unknown, visible: false };
        self.last_foreground_group = None;
        self.agent_group = None;
        self.agent_pid = None;
        self.updater_check = None;
        self.has_process_probe = false;
        self.acquisition_started_at = None;
        self.last_content_change_at = None;
        self.pending_foreground_shell_clear = false;
        self.foreground_shell_exit_reported = false;
        self.last_detection_text.clear();
        self.image_paste = None;
        self.image_paste_foreground = false;
        self.last_screen_scan_content_seq = None;
        self.startup_grace_until = None;
        self.pending_idle.clear();
        self.idle_since = None;
        self.turn_started_at = None;
        self.pending_working_since = None;
        self.waiting = None;
        self.prompt_covered_by = None;
        self.waiting_since = None;
        self.waited_out = false;
        self.answered = None;
        self.compaction = None;
        self.unsettled_since = None;
        self.blocked_at = None;
        self.owed = true;
    }

    /// Where this detector stands, for another process to go on from with [`Detector::resumed`]:
    /// a daemon handing its panes to another.
    pub fn carried(&self, now: Moment) -> Carried {
        let until = |at: Moment| at.saturating_duration_since(now);
        let (report, output_ago) = self.reporting.carried(now);
        Carried {
            agent: self.presence.current.clone(),
            misses: self.presence.consecutive_misses,
            state: self.published.state,
            visible: self.published.visible,
            emitted: self.last_emitted.clone(),
            grace_left: self.startup_grace_until.map(until),
            idle_seen_ago: self.pending_idle.started_at.map(|at| now.saturating_duration_since(at)),
            idle_confirmations: self.pending_idle.confirmations,
            foreground_group: self.last_foreground_group,
            probed: self.has_process_probe,
            shell_clear_pending: self.pending_foreground_shell_clear,
            shell_exit_reported: self.foreground_shell_exit_reported,
            title_pending: self.title_writes_at_change.is_some(),
            concluded: self.last_concluded.clone(),
            report,
            pending: self.reporting.pending_carried(now),
            output_ago,
            drift: self.reporting.drift(now),
            blocker_ago: self.reporting.blocker_ago(now),
        }
    }

    /// A detector going on from `carried`, for the pane whose process is `shell`, at `now`.
    /// `title_writes` is the pane's count here, which a title still pending is counted from.
    /// The screen is read afresh at the next tick, which finds the same agent and so publishes
    /// nothing unless its state has moved.
    pub fn resumed(
        shell: u32,
        carried: Carried,
        now: Moment,
        machine: Instant,
        title_writes: u64,
    ) -> Detector {
        let mut detector = Detector::new(shell, machine);
        detector.presence = Presence { current: carried.agent, consecutive_misses: carried.misses };
        detector.published = PublishState { state: carried.state, visible: carried.visible };
        detector.last_emitted = carried.emitted.map(|mut value| {
            value.prompt_covered_by = None;
            value
        });
        detector.idle_since = detector
            .last_emitted
            .as_ref()
            .is_some_and(|publication| publication.state == State::Idle)
            .then_some(now);
        detector.startup_grace_until = carried.grace_left.map(|left| now + left);
        detector.pending_idle = PendingIdle {
            started_at: carried.idle_seen_ago.and_then(|ago| now.checked_sub(ago)),
            confirmations: carried.idle_confirmations,
        };
        detector.last_foreground_group = carried.foreground_group;
        detector.has_process_probe = carried.probed;
        detector.pending_foreground_shell_clear = carried.shell_clear_pending;
        detector.foreground_shell_exit_reported = carried.shell_exit_reported;
        detector.title_writes_at_change = carried.title_pending.then_some(title_writes);
        detector.waiting =
            carried.concluded.as_ref().and_then(|concluded| concluded.waiting.clone());
        // When it began is not carried, so the limit starts over from the handoff.
        detector.waiting_since = detector.waiting.is_some().then_some(now);
        detector.last_concluded = carried.concluded.map(|mut value| {
            value.prompt_covered_by = None;
            value
        });
        detector.reporting = Reporting::resumed(
            carried.report,
            carried.pending,
            carried.output_ago,
            carried.drift,
            carried.blocker_ago,
            now,
        );
        detector
    }

    pub fn agent(&self) -> Option<&Agent> {
        self.presence.current.as_ref()
    }

    /// Publishes a wait the screen shows for `limit` instead of [`Detector::SCREEN_WAIT`].
    pub fn limit_waits(&mut self, limit: Duration) {
        self.wait_limit = limit;
    }

    pub fn screen_wait_ran_out(&self) -> bool {
        self.waited_out
    }

    /// The process group the pane's agent was found in; none while there is no agent, or it has
    /// not been probed since this detector began.
    pub fn agent_group(&self) -> Option<u32> {
        self.agent_group.filter(|_| self.presence.current.is_some())
    }

    /// The process the pane's agent was last found as, by the same rules that found the agent;
    /// none while there is no agent.
    pub fn agent_pid(&self) -> Option<u32> {
        self.agent_pid.filter(|_| self.presence.current.is_some())
    }

    /// What the agent says about its own state, which outranks the screen rules while it counts
    /// ([`reporting`]). Published at the next tick, but for a blocked report the rules do not
    /// read yet, which waits for the screen to sit still ([`reporting::STILL`]).
    pub fn report(&mut self, agent: Agent, state: State, now: Moment) {
        self.answered = None;
        self.compaction = None;
        self.reporting.report(agent, state, now);
    }

    /// The agent took a compaction Zeno typed at its idle prompt at `typed`, seen at `now`. A
    /// harness compacting at a person's command may say nothing of it - Claude Code fires no
    /// prompt hook for `/compact` - so the idle the agent reported before would stand and outrank
    /// its screen. The pane reads working from the next tick until one of: a state report from
    /// the agent, a change of its context ([`Detector::context_changed`]), its screen read idle
    /// after having been read at work since, a dialog, or [`COMPACTION_CAP`].
    ///
    /// Only over an idle report from before `typed`. Without one the screen rules already say
    /// what the agent does, and a report since says what came of the compaction.
    pub fn compacting(&mut self, typed: Moment, now: Moment) {
        let idle_report_before =
            self.reporting.last().is_some_and(|(state, at)| state == State::Idle && at <= typed);
        if self.presence.current.is_some() && idle_report_before {
            self.compaction = Some(Compaction { at: now, screen_worked: false });
        }
    }

    /// The agent said its context was compacted or replaced, which ends a compaction Zeno typed.
    pub fn context_changed(&mut self) {
        self.compaction = None;
    }

    /// A Return or Esc was typed into the pane at `now`. Typed at a dialog the pane reads as
    /// blocked, it may have answered it, and the pane reads working from the next tick until its
    /// screen shows what came of the key: a wait for blocked or idle sent just after the key
    /// would otherwise be answered by the dialog the key closed. Ended by a report, or after
    /// [`ANSWERED_CAP`] for a screen that never changes.
    pub fn answered(&mut self, now: Moment) {
        if self.last_emitted.as_ref().is_some_and(|emitted| emitted.state == State::Blocked) {
            let screen = self.last_detection_text.clone();
            let blocked_for = self.blocked_at.map(|at| now.saturating_duration_since(at));
            self.answered = Some(Answered { at: now, screen, changed: None, blocked_for });
        }
    }

    /// What the rules last concluded, with the agent's own report laid over it while that counts.
    /// A detector resumed from one that recorded no conclusion goes on from what was last
    /// published, so a report still counts before the rules next conclude.
    fn effective(&mut self, now: Moment, manifests: &Manifests) -> Option<Publication> {
        let concluded = self.last_concluded.clone().or_else(|| {
            let emitted = self.last_emitted.as_ref()?;
            Some(Publication::concluded(
                emitted.agent.clone(),
                emitted.state,
                if emitted.source == StateSource::Hook {
                    StateSource::Process
                } else {
                    emitted.source
                },
                emitted.waiting.clone(),
                emitted.prompt_covered_by.clone(),
            ))
        })?;
        let agent = self.presence.current.as_ref();
        let exited = self.pending_foreground_shell_clear;
        let defer_idle = self.published.state == State::Working
            && self.published.visible
            && agent.is_some_and(|agent| manifests.defers_idle_while_working(agent));
        let reported = self.reporting.in_force(agent, exited, defer_idle, now);
        let unreadable = self.reporting.unreadable(agent, reported, now);
        let overruled = self.answered.is_some() || self.compaction.is_some();
        let state = if overruled { State::Working } else { reported.unwrap_or(concluded.state) };
        Some(Publication {
            state,
            source: if overruled {
                StateSource::Screen
            } else if reported.is_some() {
                StateSource::Hook
            } else {
                concluded.source
            },
            reported: reported.is_some() && !overruled,
            unreadable,
            // A wait the screen shows is only what an idle agent is waiting on: one reported at
            // work is at work, whatever its screen still says.
            waiting: concluded.waiting.filter(|_| state == State::Idle),
            agent: concluded.agent,
            prompt_covered_by: concluded.prompt_covered_by,
            answering: self.answered.is_some(),
        })
    }

    /// Reads the pane and says what to publish. The agent is judged at `now`; how often its
    /// processes are looked for goes by `machine`.
    pub fn tick(
        &mut self,
        now: Moment,
        machine: Instant,
        pane: &mut impl Pane,
        processes: &impl Processes,
        manifests: &Manifests,
    ) -> Tick {
        let concluded =
            self.step(now, machine, pane, processes, manifests).or_else(|| self.wait_out(now));
        let mut key_ignored = None;
        self.compaction.take_if(|compaction| now >= compaction.at + COMPACTION_CAP);
        if let Some(answered) = self.answered.take_if(|answered| now >= answered.at + ANSWERED_CAP)
            && answered.changed.is_none()
        {
            key_ignored = Some(KeyIgnored { blocked_for: answered.blocked_for });
        }
        if std::mem::take(&mut self.owed) && concluded.is_none() {
            self.conclude(
                self.presence.current.clone(),
                self.published.state,
                self.concluded_source(),
            );
        }
        if self.presence.current.is_some() {
            self.reporting.output(pane.content_seq(), pane.input_at(), now);
        }
        let was_unreadable = self.last_emitted.as_ref().is_some_and(|last| last.unreadable);
        let publication = self
            .effective(now, manifests)
            .map(|mut effective| {
                if effective.state == State::Idle && effective.agent.is_some() {
                    if self.updater_running(machine, pane, processes) {
                        effective.state = State::Working;
                        effective.source = StateSource::Process;
                        effective.reported = false;
                        effective.waiting = None;
                    }
                } else {
                    self.updater_check = None;
                }
                effective
            })
            .and_then(|effective| self.settled(effective, now))
            .and_then(|effective| self.emit(effective, now));
        let unreadable_screen =
            if !was_unreadable && publication.as_ref().is_some_and(|p| p.unreadable) {
                self.reporting.unreadable_screen(now)
            } else {
                None
            };
        if let Some(publication) = &publication {
            if publication.state == State::Blocked {
                self.blocked_at.get_or_insert(now);
            } else {
                self.blocked_at = None;
            }
        }
        let next = if self.pending_idle.active() {
            PENDING_IDLE_RECHECK
        } else if self.presence.current.is_none() {
            TICK_UNIDENTIFIED
        } else {
            TICK_IDENTIFIED
        };
        let next = match self.unsettled_since {
            Some(since) => next.min((since + DIALOG_SETTLE).saturating_duration_since(now)),
            None => next,
        };
        Tick { publication, next, unreadable_screen, key_ignored }
    }

    /// An agent can leave its UI and wait in the same foreground job for an updater. Its PID
    /// still identifies the agent, but the old screen and reports no longer tell if it is idle.
    fn updater_running(
        &mut self,
        machine: Instant,
        pane: &impl Pane,
        processes: &impl Processes,
    ) -> bool {
        let Some((agent, group)) = self.agent_pid().zip(self.agent_group()) else {
            self.updater_check = None;
            return false;
        };
        if pane.foreground_group() != Some(group) {
            self.updater_check = None;
            return false;
        }

        let content_seq = pane.content_seq();
        let child = match self.updater_check.as_ref() {
            Some(last) if last.child.is_some() => {
                if machine.saturating_duration_since(last.at) < TICK_IDENTIFIED {
                    return true;
                }
                // Homebrew execs from one interpreter to another while updating. Once found,
                // only the child's identity matters until it exits or leaves the job.
                last.child.filter(|&pid| {
                    processes
                        .placed(pid)
                        .is_some_and(|child| child.parent == agent && child.group == group)
                })
            }
            Some(last)
                if last.content_seq == content_seq
                    || machine.saturating_duration_since(last.at) < PROCESS_RECHECK_IDENTIFIED =>
            {
                return false;
            }
            _ => processes.job(self.shell, group).and_then(|job| {
                job.processes.into_iter().find_map(|process| {
                    (process.pid != agent
                        && homebrew_upgrade(&process)
                        && processes
                            .placed(process.pid)
                            .is_some_and(|child| child.parent == agent && child.group == group))
                    .then_some(process.pid)
                })
            }),
        };
        self.updater_check = Some(UpdaterCheck { at: machine, content_seq, child });
        child.is_some()
    }

    #[expect(clippy::too_many_lines, reason = "one tick weighs process, screen, and settled state")]
    fn step(
        &mut self,
        now: Moment,
        machine: Instant,
        pane: &mut impl Pane,
        processes: &impl Processes,
        manifests: &Manifests,
    ) -> Option<Publication> {
        let foreground = self.check_foreground(now, machine, pane, processes, manifests);
        let mut emitted = foreground.emitted;
        let agent_changed = foreground.agent_changed;
        let agent = self.presence.current.clone();

        let process_exited = self.pending_foreground_shell_clear
            && agent.is_some()
            && !self.foreground_shell_exit_reported;

        if let Some(until) = self.startup_grace_until {
            if process_exited {
                self.startup_grace_until = None;
                self.last_screen_scan_content_seq = None;
                self.pending_idle.clear();
            } else {
                // The tick the grace runs out on is skipped too, as it was in herdr.
                if now >= until {
                    self.startup_grace_until = None;
                }
                self.pending_idle.clear();
                return emitted;
            }
        }

        let content_seq = agent.is_some().then(|| pane.content_seq());
        if self.image_paste.is_some()
            && self.pending_working_since.is_none()
            && should_skip_screen_read(ScreenReadInput {
                state: self.published.state,
                identified: agent.is_some(),
                pending_idle_active: self.pending_idle.active(),
                agent_changed,
                process_exited,
                content_seq,
                last_screen_scan_content_seq: self.last_screen_scan_content_seq,
            })
        {
            return emitted;
        }

        let content = screen_text(&pane.screen_text());
        self.last_screen_scan_content_seq = content_seq;
        let content_changed = content != self.last_detection_text;
        self.last_detection_text.clone_from(&content);
        self.image_paste =
            Some(agent.as_ref().is_some_and(|agent| manifests.image_paste(agent, &content)));
        // The title is read only once the screen alone has not decided: reading a new one clears
        // the mark that the title is the last agent's, which a handoff carries.
        if !process_exited
            && let Some(alone) = manifests.screen_alone_verdict(agent.as_ref(), &content)
        {
            return self.covered_prompt(agent, &alone, manifests).or(emitted);
        }
        sync_content_change_acquisition(
            self.presence.current.is_some(),
            foreground.group_changed,
            content_changed,
            machine,
            &mut self.acquisition_started_at,
            &mut self.last_content_change_at,
        );

        let detection = if process_exited {
            exited_detection()
        } else {
            let title = self.current_title(pane);
            let progress = pane.progress();
            let input = Input { screen: &content, title: &title, progress: &progress };
            let detection = manifests.detect(agent.as_ref(), input);
            let progress_cleared = agent.is_some() && self.reporting.progress_cleared(&progress);
            if detection.skip_state_update {
                return self.covered_prompt(agent, &detection, manifests).or(emitted);
            }
            if let Some(agent) = agent.as_ref() {
                // Codex can draw an empty composer and spin only its title during MCP startup.
                // Wait for the title to clear or for the screen or a hook to show a turn.
                if detection.state == State::Working
                    && !title.is_empty()
                    && self.published.state == State::Unknown
                    && self
                        .last_emitted
                        .as_ref()
                        .is_none_or(|publication| publication.state == State::Unknown)
                    && manifests.defers_idle_while_working(agent)
                    && manifests.detect(Some(agent), Input { title: "", ..input }).state
                        == State::Idle
                {
                    return emitted;
                }
                let idle =
                    progress_cleared && detection.state == State::Idle && detection.rule.is_some();
                let idle = idle.then_some((input, content_seq));
                self.weigh_prompt(agent, idle, pane, manifests, now);
            }
            detection
        };

        let detection = self.startup_detection(detection, process_exited, manifests);
        if self.holds_unprompted_working(detection.state, pane, manifests, now) {
            return emitted;
        }

        let covered = screen_cover(manifests, agent.as_ref(), &detection);
        let cover_changed = self.prompt_covered_by != covered;
        self.prompt_covered_by = covered;
        let matched = detection.rule.is_some();
        if !process_exited {
            self.reporting.rules(detection.state, detection.rule, detection.visible, now);
        }
        self.weigh_answer(&content, detection.state, process_exited);
        self.weigh_compaction(detection.state, matched, process_exited);
        let waiting = self.screen_waits(detection.waiting, now);
        let next = PublishState { state: detection.state, visible: detection.visible };
        let source =
            if !process_exited && matched { StateSource::Screen } else { StateSource::Process };
        if decide_transition(
            self.published,
            next,
            agent_changed,
            process_exited,
            now,
            &mut self.pending_idle,
        ) {
            if next.state == State::Idle
                && next.visible
                && next != self.published
                && !process_exited
                && let Some(agent) = agent.as_ref()
                && manifests.defers_idle_while_working(agent)
            {
                self.reporting.retire_working(agent);
            }
            self.published = next;
            self.waiting = waiting;
            if process_exited {
                self.foreground_shell_exit_reported = true;
            }
            emitted = self.conclude(agent, next.state, source).or(emitted);
        } else if next == self.published
            && (waiting != self.waiting || source != self.concluded_source())
        {
            self.waiting = waiting;
            emitted = self.conclude(agent, next.state, source).or(emitted);
        } else if cover_changed {
            emitted =
                self.conclude(agent, self.published.state, self.concluded_source()).or(emitted);
        }
        emitted
    }

    fn startup_detection(
        &self,
        mut detection: Detection,
        process_exited: bool,
        manifests: &Manifests,
    ) -> Detection {
        // A slow launch can leave only shell output for longer than the startup grace.
        if !process_exited
            && self.published.state == State::Unknown
            && detection.rule.is_none()
            && self.agent().is_some_and(|agent| manifests.has_idle_rule(agent))
        {
            detection.state = State::Unknown;
        }
        detection
    }

    fn holds_unprompted_working(
        &mut self,
        state: State,
        pane: &impl Pane,
        manifests: &Manifests,
        now: Moment,
    ) -> bool {
        if state == State::Working
            && let Some(idle_since) = self.idle_since
            && self.agent().is_some_and(|agent| manifests.defers_idle_while_working(agent))
            && !self.input_can_start_turn(pane, idle_since, now)
            && !self
                .reporting
                .last()
                .is_some_and(|(state, at)| state == State::Working && at >= idle_since)
        {
            // A spinner alone can be background activity. Give it the same time to disagree
            // with idle as a screen contradicting a hook report.
            let since = *self.pending_working_since.get_or_insert(now);
            return now.saturating_duration_since(since) < reporting::DISAGREE;
        }
        self.pending_working_since = None;
        false
    }

    fn input_can_start_turn(&self, pane: &impl Pane, idle_since: Moment, now: Moment) -> bool {
        pane.input_at().is_some_and(|at| {
            at >= idle_since
                // Codex can submit a follow-up queued during the last turn as soon as it stops.
                || (now.saturating_duration_since(idle_since) < reporting::DISAGREE
                    && self.turn_started_at.is_some_and(|started| at > started))
        })
    }

    /// Lets go of a working report once `idle`, a screen the rules read idle with the pane's
    /// content count at it, has stayed at an empty prompt for long enough
    /// ([`Reporting::at_prompt`]): the turn ended and no hook said so.
    ///
    /// A narrow Claude Code pane can look idle during a stalled stream. The caller requires a
    /// progress bar that ran and cleared before an empty prompt can end the report.
    fn weigh_prompt(
        &mut self,
        agent: &Agent,
        idle: Option<(Input<'_>, Option<u64>)>,
        pane: &mut impl Pane,
        manifests: &Manifests,
        now: Moment,
    ) {
        let working = self.reporting.last().is_some_and(|(state, _)| state == State::Working);
        let at_prompt = idle
            .filter(|_| working)
            .and_then(|(input, seq)| Some((input, seq, manifests.above_prompt(agent, input)?)));
        let Some((input, content_seq, above)) = at_prompt else {
            self.reporting.left_prompt();
            return;
        };
        let shown = manifests.prompt(agent, input, input.screen);
        if !self.reporting.at_prompt(above, shown, now) {
            return;
        }
        let (drawn, typed) = pane.drawn_and_typed();
        if content_seq != Some(pane.content_seq()) {
            // These cells may be a newer screen than the one the rules read. The next tick reads
            // both again.
            return;
        }
        let input = Input { screen: &drawn, ..input };
        if manifests.prompt(agent, input, &typed) == Some(Prompt::Empty) {
            self.reporting.retire_working(agent);
        }
        self.reporting.left_prompt();
    }

    fn covered_prompt(
        &mut self,
        agent: Option<Agent>,
        detection: &Detection,
        manifests: &Manifests,
    ) -> Option<Publication> {
        self.prompt_covered_by = screen_cover(manifests, agent.as_ref(), detection);
        self.reporting.left_prompt();
        self.pending_idle.clear();
        self.pending_working_since = None;
        self.conclude(agent, self.published.state, StateSource::Screen)
    }

    /// Probes the foreground when something suggests it changed, and acts on what it finds.
    fn check_foreground(
        &mut self,
        now: Moment,
        machine: Instant,
        pane: &mut impl Pane,
        processes: &impl Processes,
        manifests: &Manifests,
    ) -> Foreground {
        let foreground_group = pane.foreground_group();
        let group_changed = foreground_group_changed(foreground_group, self.last_foreground_group);
        let mut foreground = Foreground { group_changed, agent_changed: false, emitted: None };
        if !should_probe_foreground_job(ProbeInput {
            identified: self.presence.current.is_some(),
            foreground_group,
            last_foreground_group: self.last_foreground_group,
            has_process_probe: self.has_process_probe,
            acquisition_age: self
                .acquisition_started_at
                .map(|started| machine.saturating_duration_since(started)),
            pending_foreground_shell_clear: self.pending_foreground_shell_clear,
            elapsed_since_process_check: machine.saturating_duration_since(self.last_process_check),
            agent_recheck: self.agent_recheck,
            changed_since_process_check: self
                .last_content_change_at
                .is_some_and(|changed| changed > self.last_process_check),
        }) {
            return foreground;
        }

        self.last_process_check = machine;
        let had_process_probe = self.has_process_probe;
        self.has_process_probe = true;
        let found = probe(self.shell, foreground_group, processes, manifests);
        self.image_paste_foreground = found.agent.is_some() && !found.shell_in_foreground;
        let previous = self.presence.current.clone();
        let action = foreground_shell_agent_action(
            previous.as_ref(),
            found.agent.as_ref(),
            found.shell_in_foreground,
            self.foreground_shell_exit_reported,
        );
        let changed = self.apply(action, previous.as_ref(), found.agent.clone());
        self.last_foreground_group =
            process_group_for_change_tracking(foreground_group, found.group);
        if found.agent.is_some() {
            self.agent_group = found.group;
            self.agent_pid = found.pid;
            self.acquisition_started_at = None;
            self.last_content_change_at = None;
        } else if self.presence.current.is_none()
            && group_changed
            && (had_process_probe || !found.shell_in_foreground)
        {
            // Even on a pane's first probe, a job other than the shell may be one still exec'ing
            // into its agent, which then changes neither the group nor, if it prints nothing,
            // the screen.
            self.acquisition_started_at = Some(machine);
        }
        if !changed {
            return foreground;
        }
        foreground.agent_changed = true;
        self.updater_check = None;
        self.prompt_covered_by = None;
        let agent = self.presence.current.clone();
        if agent != previous || action == ForegroundShellAgentAction::ReportReplacementProcess {
            self.reporting.agent_changed();
            self.pending_idle.clear();
            self.idle_since = None;
            self.turn_started_at = None;
            self.pending_working_since = None;
            self.last_screen_scan_content_seq = None;
            // A new agent must not inherit the last one's title or progress.
            pane.agent_changed();
            self.title_writes_at_change = Some(pane.title_writes());
            if agent.is_some() {
                // Unknown until its screen counts, not idle as herdr had it: a dialog an agent
                // opens before its session starts is on screen inside the grace, and a caller
                // told idle there - `pane wait`, the doorbell - would type into the dialog.
                self.startup_grace_until = Some(now + STARTUP_GRACE);
                self.published = PublishState { state: State::Unknown, visible: false };
                self.waiting = None;
                foreground.emitted = self.conclude(agent, State::Unknown, StateSource::Process);
            } else {
                self.startup_grace_until = None;
            }
        }
        foreground
    }

    fn apply(
        &mut self,
        action: ForegroundShellAgentAction,
        previous: Option<&Agent>,
        found: Option<Agent>,
    ) -> bool {
        match action {
            ForegroundShellAgentAction::ReportReplacementProcess => {
                self.pending_foreground_shell_clear = false;
                self.foreground_shell_exit_reported = false;
                self.presence.observe(previous.cloned());
                true
            }
            ForegroundShellAgentAction::ReportProcessExit => {
                self.pending_foreground_shell_clear = true;
                false
            }
            ForegroundShellAgentAction::ClearAgent => {
                self.pending_foreground_shell_clear = false;
                self.foreground_shell_exit_reported = false;
                self.presence.clear()
            }
            ForegroundShellAgentAction::ObserveProbe => {
                self.pending_foreground_shell_clear = false;
                self.foreground_shell_exit_reported = false;
                self.presence.observe(found)
            }
        }
    }

    pub fn image_paste_ready(&self) -> bool {
        self.image_paste == Some(true)
            && self.image_paste_foreground
            && self.last_emitted.as_ref().is_some_and(|published| {
                published.agent == self.presence.current
                    && !published.unreadable
                    && matches!(published.state, State::Idle | State::Working)
            })
    }

    /// The title stands unread, as the last agent's, until a program writes another.
    pub fn title_inherited(&self) -> bool {
        self.title_writes_at_change.is_some()
    }

    fn current_title(&mut self, pane: &impl Pane) -> String {
        if self.title_writes_at_change == Some(pane.title_writes()) {
            return String::new();
        }
        self.title_writes_at_change = None;
        title(&pane.title())
    }

    /// What the screen says the agent waits on (`read`), unless it has said so past the limit.
    /// The limit starts over once the screen stops saying it, as a new turn makes it.
    fn screen_waits(&mut self, read: Option<String>, now: Moment) -> Option<String> {
        if read.is_none() {
            (self.waiting_since, self.waited_out) = (None, false);
            return None;
        }
        if self.waited_out {
            return None;
        }
        self.waiting_since.get_or_insert(now);
        read
    }

    /// Stops publishing a wait the screen has shown for longer than the limit, returning what
    /// that concludes. Weighed on every tick, since an idle screen that goes on saying the same
    /// thing is not read again.
    fn wait_out(&mut self, now: Moment) -> Option<Publication> {
        let since = self.waiting_since?;
        if self.waiting.is_none() || now.saturating_duration_since(since) < self.wait_limit {
            return None;
        }
        (self.waiting, self.waiting_since, self.waited_out) = (None, None, true);
        self.conclude(self.presence.current.clone(), self.published.state, self.concluded_source())
    }

    /// Records what the rules concluded, returning it when it changed.
    /// Weighs a screen read while a dialog answered reads working, which the rules read as
    /// `read`, and ends that once the screen shows what came of the key. A blocked report from
    /// before the key goes with it, unless the screen shows a dialog still.
    fn weigh_answer(&mut self, screen: &str, read: State, exited: bool) {
        let Some(answered) = self.answered.as_mut() else { return };
        if !exited && !answered.shown(screen, read) {
            return;
        }
        if read != State::Blocked {
            self.reporting.answered(answered.at);
        }
        self.answered = None;
    }

    /// Weighs a screen read while a compaction Zeno typed reads working, which the rules read as
    /// `read`, by a rule when `ruled`. A compaction has run once a screen read at work since it
    /// was taken is read idle by a rule: an idle screen read before that may be the prompt it was
    /// typed at, drawn before the harness began. A dialog, or the agent's program gone, ends it
    /// at once.
    fn weigh_compaction(&mut self, read: State, ruled: bool, exited: bool) {
        let Some(compaction) = self.compaction.as_mut() else { return };
        match read {
            _ if exited => self.compaction = None,
            State::Blocked => self.compaction = None,
            State::Working => compaction.screen_worked = true,
            State::Idle if ruled && compaction.screen_worked => self.compaction = None,
            _ => {}
        }
    }

    fn concluded_source(&self) -> StateSource {
        self.last_concluded.as_ref().map_or(StateSource::Process, |said| said.source)
    }

    fn conclude(
        &mut self,
        agent: Option<Agent>,
        state: State,
        source: StateSource,
    ) -> Option<Publication> {
        let publication = Publication::concluded(
            agent,
            state,
            source,
            self.waiting.clone(),
            self.prompt_covered_by.clone(),
        );
        if self.last_concluded.as_ref() == Some(&publication) {
            return None;
        }
        self.last_concluded = Some(publication.clone());
        Some(publication)
    }

    /// Holds back a publication that would newly read blocked until the pane has read blocked
    /// for [`DIALOG_SETTLE`], whether the screen rules or the agent's own report said so: a
    /// dialog can be drawn before it takes keys.
    fn settled(&mut self, publication: Publication, now: Moment) -> Option<Publication> {
        let newly_blocked = publication.state == State::Blocked
            && self.last_emitted.as_ref().is_none_or(|emitted| emitted.state != State::Blocked);
        if !newly_blocked {
            self.unsettled_since = None;
            return Some(publication);
        }
        let since = *self.unsettled_since.get_or_insert(now);
        if now.saturating_duration_since(since) < DIALOG_SETTLE {
            return None;
        }
        self.unsettled_since = None;
        Some(publication)
    }

    fn emit(&mut self, publication: Publication, now: Moment) -> Option<Publication> {
        let active = |state| matches!(state, State::Working | State::Blocked);
        if active(publication.state)
            && self.last_emitted.as_ref().is_none_or(|before| !active(before.state))
        {
            self.turn_started_at = Some(now);
        }
        if publication.state == State::Idle {
            self.idle_since.get_or_insert(now);
        } else {
            self.idle_since = None;
        }
        if self.last_emitted.as_ref() == Some(&publication) {
            return None;
        }
        self.last_emitted = Some(publication.clone());
        Some(publication)
    }
}

fn screen_cover(
    manifests: &Manifests,
    agent: Option<&Agent>,
    detection: &Detection,
) -> Option<String> {
    manifests.shows(agent?, detection.rule.as_deref()?).map(str::to_string)
}

/// A compaction Zeno typed, taken at `at`.
#[derive(Debug)]
struct Compaction {
    at: Moment,
    /// Whether the rules have read the screen at work since the compaction was taken.
    screen_worked: bool,
}

/// A Return or Esc typed at a dialog, and the screens read since.
#[derive(Debug)]
struct Answered {
    at: Moment,
    /// The screen the dialog was read from.
    screen: String,
    /// The last screen read since, once one has differed from `screen`.
    changed: Option<String>,
    /// How long the pane had been published blocked when the key came, when known.
    blocked_for: Option<Duration>,
}

impl Answered {
    /// Whether a screen read now, which the rules read as `read`, shows what came of the key.
    ///
    /// Its text must differ from the dialog's: the content count moves on any output, a cursor
    /// hidden over a dialog still drawn among it. A changed screen read otherwise than blocked
    /// shows it at once. One read as blocked shows it once a read finds the same text again,
    /// since a frame part way through the redraw can still hold the dialog's rows.
    fn shown(&mut self, screen: &str, read: State) -> bool {
        if self.changed.is_none() && screen == self.screen {
            return false;
        }
        let still = self.changed.as_deref() == Some(screen);
        self.changed = Some(screen.to_string());
        read != State::Blocked || still
    }
}

/// Where a [`Detector`] stands, as another process needs it to go on ([`Detector::carried`]).
/// What only this process could use - when it last looked, the screen text it last read - is
/// left out, and read again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "the detector's own flags, one each")]
pub struct Carried {
    pub agent: Option<Agent>,
    pub misses: u8,
    pub state: State,
    pub visible: bool,
    pub emitted: Option<Publication>,
    pub grace_left: Option<Duration>,
    pub idle_seen_ago: Option<Duration>,
    pub idle_confirmations: u8,
    pub foreground_group: Option<u32>,
    pub probed: bool,
    pub shell_clear_pending: bool,
    pub shell_exit_reported: bool,
    pub title_pending: bool,
    /// What the screen rules last concluded.
    pub concluded: Option<Publication>,
    /// The agent's own report.
    pub report: Option<CarriedReport>,
    /// A blocked report waiting for the screen to sit still before it counts.
    pub pending: Option<CarriedReport>,
    /// How long ago the pane last produced output, which a working report goes stale from.
    pub output_ago: Option<Duration>,
    /// Where telling that the rules cannot read the screen stands.
    pub drift: Drift,
    /// How long a prompt the rules can see has been on screen, which a working report is set
    /// aside for.
    pub blocker_ago: Option<Duration>,
}

/// An agent's own report, as another process needs it to go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedReport {
    pub agent: Agent,
    pub state: State,
    /// How long ago it came.
    pub ago: Duration,
    /// Whether the rules had read the same state since it came.
    pub confirmed: bool,
}

/// What checking the foreground came to.
struct Foreground {
    group_changed: bool,
    agent_changed: bool,
    emitted: Option<Publication>,
}

#[derive(Debug)]
struct UpdaterCheck {
    at: Instant,
    content_seq: u64,
    child: Option<u32>,
}

/// The agent a pane is running, which survives a few probes that miss it: a probe can land
/// while the agent is between processes, and forgetting it then would publish the pane as
/// unknown and then idle again.
#[derive(Debug, Default)]
struct Presence {
    current: Option<Agent>,
    consecutive_misses: u8,
}

impl Presence {
    fn clear(&mut self) -> bool {
        self.consecutive_misses = 0;
        self.current.take().is_some()
    }

    /// Returns whether the agent changed.
    fn observe(&mut self, found: Option<Agent>) -> bool {
        if let Some(agent) = found {
            self.consecutive_misses = 0;
            if self.current.as_ref() == Some(&agent) {
                return false;
            }
            self.current = Some(agent);
            return true;
        }
        if self.current.is_none() {
            self.consecutive_misses = 0;
            return false;
        }
        self.consecutive_misses = self.consecutive_misses.saturating_add(1);
        if self.consecutive_misses < AGENT_MISS_CONFIRMATION_ATTEMPTS {
            return false;
        }
        self.clear()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForegroundShellAgentAction {
    ObserveProbe,
    ReportProcessExit,
    ReportReplacementProcess,
    ClearAgent,
}

/// What a probe means for the agent the pane had. The pane's shell back in the foreground is
/// the agent exiting, but the agent is not forgotten at once: an idle for it is published
/// first, so whatever waits on it sees it finish before the pane becomes unknown.
fn foreground_shell_agent_action(
    previous: Option<&Agent>,
    found: Option<&Agent>,
    shell_in_foreground: bool,
    process_exit_reported: bool,
) -> ForegroundShellAgentAction {
    let Some(previous) = previous else {
        return ForegroundShellAgentAction::ObserveProbe;
    };
    if process_exit_reported {
        return if found == Some(previous) {
            ForegroundShellAgentAction::ReportReplacementProcess
        } else if found.is_none() {
            ForegroundShellAgentAction::ClearAgent
        } else {
            ForegroundShellAgentAction::ObserveProbe
        };
    }
    if found.is_some() {
        return ForegroundShellAgentAction::ObserveProbe;
    }
    if shell_in_foreground {
        return ForegroundShellAgentAction::ReportProcessExit;
    }
    ForegroundShellAgentAction::ObserveProbe
}

#[derive(Debug, Clone, Copy)]
#[expect(clippy::struct_excessive_bools, reason = "the probe decision's inputs, one each")]
struct ProbeInput {
    identified: bool,
    foreground_group: Option<u32>,
    last_foreground_group: Option<u32>,
    has_process_probe: bool,
    acquisition_age: Option<Duration>,
    pending_foreground_shell_clear: bool,
    elapsed_since_process_check: Duration,
    agent_recheck: Duration,
    /// Whether the screen changed while acquiring after the last probe.
    changed_since_process_check: bool,
}

fn foreground_group_changed(foreground_group: Option<u32>, last: Option<u32>) -> bool {
    foreground_group != last && (foreground_group.is_some() || last.is_some())
}

/// Only a group the terminal reported drives change detection. Remembering one the probe
/// inferred would read as a change on every tick while the terminal stays silent.
fn process_group_for_change_tracking(observed: Option<u32>, probed: Option<u32>) -> Option<u32> {
    observed?;
    probed.or(observed)
}

/// Probing reads several processes' arguments, so it happens when something suggests the
/// answer changed - the foreground group moved, a probe is owed, the screen started changing
/// in a pane with no agent yet - and otherwise only now and then, as a safety net.
fn should_probe_foreground_job(input: ProbeInput) -> bool {
    if input.pending_foreground_shell_clear {
        return true;
    }
    let group_changed =
        foreground_group_changed(input.foreground_group, input.last_foreground_group);

    if let Some(age) = input.acquisition_age {
        let interval = if age <= PROCESS_ACQUISITION_FAST_WINDOW {
            PROCESS_ACQUISITION_FAST_RECHECK
        } else {
            PROCESS_ACQUISITION_SLOW_RECHECK
        };
        if age <= PROCESS_ACQUISITION_WINDOW && input.elapsed_since_process_check >= interval {
            return true;
        }
        // A job that execs after the window's last probe and paints before it closes would
        // otherwise go unfound: its paint cannot open a window while this one is open, and
        // nothing probes a pane whose group holds still once it has closed.
        if age > PROCESS_ACQUISITION_WINDOW && input.changed_since_process_check {
            return true;
        }
    }

    if !input.identified {
        return !input.has_process_probe
            || group_changed
            || (input.foreground_group.is_none()
                && input.elapsed_since_process_check >= PROCESS_RECHECK_MISSING_FOREGROUND_GROUP);
    }
    group_changed || input.elapsed_since_process_check >= input.agent_recheck
}

/// Output in a pane with no agent yet opens a window of faster probes: a wrapper that starts
/// its agent a moment later, in the same group, changes no group to notice.
fn sync_content_change_acquisition(
    identified: bool,
    group_changed: bool,
    content_changed: bool,
    now: Instant,
    acquisition_started_at: &mut Option<Instant>,
    last_content_change_at: &mut Option<Instant>,
) {
    if identified || group_changed {
        return;
    }
    if content_changed {
        let should_start = acquisition_started_at.is_none_or(|started| {
            now.saturating_duration_since(started) > PROCESS_ACQUISITION_WINDOW
                && last_content_change_at.is_none_or(|last| {
                    now.saturating_duration_since(last) >= PROCESS_ACQUISITION_IDLE_RESET
                })
        });
        if should_start {
            *acquisition_started_at = Some(now);
        }
        *last_content_change_at = Some(now);
        return;
    }
    let (Some(started), Some(last_change)) = (*acquisition_started_at, *last_content_change_at)
    else {
        return;
    };
    if now.saturating_duration_since(started) > PROCESS_ACQUISITION_WINDOW
        && now.saturating_duration_since(last_change) >= PROCESS_ACQUISITION_IDLE_RESET
    {
        *acquisition_started_at = None;
        *last_content_change_at = None;
    }
}

#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "herdr's inputs, kept so its tests port as they were"
)]
struct ScreenReadInput {
    state: State,
    identified: bool,
    pending_idle_active: bool,
    agent_changed: bool,
    process_exited: bool,
    content_seq: Option<u64>,
    last_screen_scan_content_seq: Option<u64>,
}

/// An idle agent whose output has not moved since its screen was last read has nothing new
/// to say, and reading a screen is the loop's one real cost.
fn should_skip_screen_read(input: ScreenReadInput) -> bool {
    if input.state != State::Idle
        || !input.identified
        || input.pending_idle_active
        || input.agent_changed
        || input.process_exited
    {
        return false;
    }
    input.content_seq.is_some() && input.last_screen_scan_content_seq == input.content_seq
}

/// What was last published, as the transition rules compare it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PublishState {
    state: State,
    visible: bool,
}

/// Holds a working agent's plain idle - idle because no rule matched - until it has been seen
/// on three rechecks or has lasted 700 ms. An agent between two outputs looks idle for a frame.
#[derive(Debug, Default)]
struct PendingIdle {
    started_at: Option<Moment>,
    confirmations: u8,
}

impl PendingIdle {
    fn active(&self) -> bool {
        self.started_at.is_some()
    }

    fn clear(&mut self) {
        self.started_at = None;
        self.confirmations = 0;
    }

    fn should_hold_working_to_idle(
        &mut self,
        previous: PublishState,
        next: PublishState,
        agent_changed: bool,
        process_exited: bool,
        now: Moment,
    ) -> bool {
        let working_to_plain_idle = previous.state == State::Working
            && next.state == State::Idle
            && !next.visible
            && !agent_changed
            && !process_exited;
        if !working_to_plain_idle {
            self.clear();
            return false;
        }
        let Some(started_at) = self.started_at else {
            self.started_at = Some(now);
            self.confirmations = 0;
            return true;
        };
        if now.saturating_duration_since(started_at) >= PENDING_IDLE_CAP {
            self.clear();
            return false;
        }
        self.confirmations = self.confirmations.saturating_add(1);
        if self.confirmations >= PENDING_IDLE_CONFIRMATIONS {
            self.clear();
            return false;
        }
        true
    }
}

/// Whether `next` is published. herdr's rule is that a change of state or of its visibility
/// is, as is anything on an agent change or exit, unless it is a plain idle being held.
fn decide_transition(
    previous: PublishState,
    next: PublishState,
    agent_changed: bool,
    process_exited: bool,
    now: Moment,
    pending_idle: &mut PendingIdle,
) -> bool {
    if pending_idle.should_hold_working_to_idle(previous, next, agent_changed, process_exited, now)
    {
        return false;
    }
    next != previous || agent_changed || process_exited
}

/// What a pane reads as once its agent's process has exited: idle, on the evidence of the exit
/// itself rather than of anything on the screen.
fn exited_detection() -> Detection {
    Detection {
        state: State::Idle,
        visible: true,
        skip_state_update: false,
        rule: None,
        waiting: None,
    }
}

#[cfg(test)]
mod tests;
