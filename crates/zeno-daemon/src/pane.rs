//! A pane's record and the body that holds its content.
//!
//! [`Pane::start`] takes a PTY master, a terminal and its process. A pane handed over by a
//! daemon being replaced (MIP-3, section 10; Fencil: daemon-live-handoff) arrives with a terminal
//! rebuilt from replay.
//! Its process stays another daemon's child.
//!
//! Each terminal pane runs three threads: a reader that feeds every chunk of output to the pane's
//! terminal, a writer that is the only thing writing to the program, and, with a child, a
//! waiter that reaps it. None of them takes the session lock except the waiter, whose pane
//! has ended.

use std::collections::HashSet;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;

use crate::clock::{self, Moment};
use crate::command_status::{Command, Foreground};
use crate::compaction::Compaction;
use crate::detect::{self, Detecting, Detection};
use crate::effects::{self, Happened, Reported, Reports};
use crate::hold::{Hold, Leaving};
use crate::input::Receipt;
use crate::kill::{group_in_session, kill_groups, kill_unowned_group};
use crate::messages::Block;
use crate::persist::Persister;
use crate::process;
use crate::program_resume;
use crate::pty;
use crate::pty::Grid;
use crate::screen::{Cleared, Screen, Settled};
use crate::scrollback::{LastSave, Saved, Saver};
use crate::scrollback_compression;
use crate::scrollback_save;
use crate::session::Turn;
use crate::session_name::SessionName;
use crate::settle::{self, Round, Unwritten};
use crate::stream::{self, Bridge, Refusal, Written};
use crate::unread::{self, Unread};
use crate::writer::{self, Admitted, Discards, Encoding, Input, OwnedKey, Stamped, Writer};

/// Told when a pane's process has ended, with the pane's serial and, when this daemon saw the
/// process end, how it ended.
pub(crate) type Ended = Arc<dyn Fn(u64, Option<i32>) + Send + Sync>;

/// How long after output the reader looks at which directory the pane's program is in, for a
/// shell that does not report it with OSC 7. Checked at most this often during a flood.
const CWD_CADENCE: Duration = Duration::from_millis(100);

/// How long what runs in a closed pane has to end after its hang-up before it is killed.
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(3);

/// How long a closed pane's processes are killed for. With [`KILL_GRACE`] it stays under what a
/// stopping daemon ([`wait_for_kills`]) and a reopened pane wait, which is a second past the grace.
const KILL_WITHIN: Duration = Duration::from_millis(750);

/// How many hung-up panes may still have processes to kill, for a stopping daemon to wait on:
/// once it exits, nothing would kill them.
struct Killing {
    outstanding: Mutex<usize>,
    done: Condvar,
}

/// How many times this daemon has resized a pane, which orders its panes by their last resize.
static RESIZES: AtomicU64 = AtomicU64::new(0);

static KILLING: Killing = Killing { outstanding: Mutex::new(0), done: Condvar::new() };

#[derive(Debug, Default)]
enum ReapState {
    #[default]
    Available,
    Held,
    Reaped,
}

#[derive(Debug, Default)]
struct Reaping {
    state: Mutex<ReapState>,
    released: Condvar,
}

struct ReapHold(Arc<Reaping>);

impl Reaping {
    fn hold(self: &Arc<Self>) -> Option<ReapHold> {
        let mut state = poison::lock(&self.state, "daemon.pane.reaping");
        if !matches!(*state, ReapState::Available) {
            return None;
        }
        *state = ReapState::Held;
        Some(ReapHold(Arc::clone(self)))
    }
}

impl Drop for ReapHold {
    fn drop(&mut self) {
        *poison::lock(&self.0.state, "daemon.pane.reaping") = ReapState::Available;
        self.0.released.notify_one();
    }
}

/// Waits until every process group hung up so far is gone or killed, at most `within`.
pub(crate) fn wait_for_kills(within: Duration) {
    let outstanding = poison::lock(&KILLING.outstanding, "daemon.pane.killing");
    let _ = KILLING.done.wait_timeout_while(outstanding, within, |outstanding| *outstanding > 0);
}

/// Kills whatever of `groups` is still running [`KILL_GRACE`] after its hang-up: a program that
/// ignores SIGHUP would otherwise outlive its pane for as long as the machine runs.
fn kill_after_grace(groups: Vec<i32>, shell: Option<i32>, held: Option<ReapHold>, pane: &str) {
    if groups.is_empty() {
        return;
    }
    let finished = || {
        *poison::lock(&KILLING.outstanding, "daemon.pane.killing") -= 1;
        KILLING.done.notify_all();
    };
    *poison::lock(&KILLING.outstanding, "daemon.pane.killing") += 1;
    let name = format!("kill {pane}");
    let killing = pane.to_string();
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        kill_what_outlasts(KILL_GRACE, groups, shell, held.as_ref(), &killing);
        drop(held);
        finished();
    });
    if let Err(error) = spawned {
        finished();
        log::error(
            "daemon.pane.not_killed",
            fields! {
                "pane" => pane,
                "error" => error,
                "impact" => "a program in the closed pane that ignores its hang-up keeps running",
                "check" => "whether the daemon is out of threads",
            },
        );
    }
}

fn kill_what_outlasts(
    grace: Duration,
    mut groups: Vec<i32>,
    shell: Option<i32>,
    held: Option<&ReapHold>,
    pane: &str,
) {
    let owned = shell.filter(|_| held.is_some());
    let deadline = clock::machine_now() + grace;
    loop {
        groups.retain(|&group| {
            if Some(group) == owned {
                pty::group_exists(group)
                    && (pty::process_started(group).is_some()
                        || !process::living_members(group).is_empty())
            } else {
                shell.is_some_and(|session| group_in_session(group, session))
            }
        });
        if groups.is_empty() {
            return;
        }
        if clock::machine_now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for group in groups {
        if Some(group) != owned {
            if shell.is_some_and(|session| kill_unowned_group(group, session)) {
                log::info("daemon.pane.kill_sent", fields! { "pane" => pane, "group" => group });
            }
            continue;
        }
        if !kill_groups(&[group], KILL_WITHIN, &format!("the closed pane {pane}")).is_empty() {
            continue;
        }
        log::warn(
            "daemon.pane.killed",
            fields! {
                "pane" => pane,
                "group" => group,
                "impact" => "processes of a closed pane that were still running after its \
                             hang-up were killed",
                "check" => "whether the pane's program traps or ignores SIGHUP",
            },
        );
    }
}

/// The input and process identity needed to check a prompt after handoff.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PromptInput {
    #[serde(rename = "last_input_ns", with = "clock::handoff_time::optional")]
    last_input: Option<Moment>,
    #[serde(rename = "someone_typed_ns", with = "clock::handoff_time::optional")]
    someone_typed: Option<Moment>,
    foreground_group: Option<i32>,
    agent: Option<(u32, u64)>,
}

/// What a pane's threads and the daemon's connections share.
#[derive(Debug)]
pub(crate) struct PaneIo {
    pub(crate) serial: u64,
    master: Arc<OwnedFd>,
    /// The pane's lock: its terminal, and where its output stands.
    screen: Mutex<Screen>,
    /// The pane's size ([`Grid::to_bits`]), written under the pane's lock and read without it,
    /// so that nothing holding the session lock waits on a pane's.
    grid: AtomicU64,
    /// When the pane was last resized, as its place among the daemon's resizes ([`RESIZES`]).
    /// Zero for a pane still at the size it was made with.
    resized: AtomicU64,
    /// The pane's modes as the writer encodes against them, refreshed under the pane's lock.
    encoding: Arc<Mutex<Encoding>>,
    input: Mutex<InputQueue>,
    first_prompt_held: AtomicBool,
    /// What the writer is to leave unwritten of what is queued, and what not to queue.
    discards: Arc<Discards>,
    /// Set when the session forgets the pane, under the session's lock, before anything else of
    /// the pane is let go: after it, the pane's name may belong to another pane.
    closed: AtomicBool,
    /// Set when the manifests this pane's agent is detected by have changed, for its reader to
    /// start detection over on its next tick.
    reset_detection: AtomicBool,
    /// Wakes the reader waiting for its bridge's credit.
    flow: Flow,
    /// Told when the pane's size changes, which a restart keeps. None in tests of a lone pane.
    persister: Option<Arc<Persister>>,
    /// Writes the pane's scrollback to disk. None in tests of a lone pane.
    scrollback: Option<Arc<Saver>>,
    /// The screen's content count when its scrollback was last saved, and the store's count of
    /// times saving was switched on or off, so that a pane closed with nothing new is not saved
    /// again. None before any save.
    scrollback_saved: Mutex<Option<(u64, u64)>>,
    /// Stops the reader while the pane is handed to another daemon.
    hold: Hold,
    /// What was asked of the pane while it was held, done only if the handoff fails. Taken
    /// only under the pane's lock, so a request sees the hold and records itself, or the
    /// release sees the record, and never neither.
    deferred: Mutex<Deferred>,
    /// Where the reader's agent detection stood when it was last held.
    carried: Mutex<Option<proto::handoff::Detection>>,
    program_resume: Mutex<program_resume::Live>,
    pending_resume: Mutex<Option<program_resume::Pending>>,
    osc_framing: Mutex<zeno_detect::OscFraming>,
    /// What the pane's agent last said about its own state, for the reader to hand detection.
    self_report: Mutex<Option<(String, zeno_detect::State)>>,
    /// A Return or Esc somebody typed, for the reader to tell detection: it may have answered a
    /// dialog.
    answered: AtomicBool,
    /// When a compaction the daemon typed and the agent took was typed, for the reader to tell
    /// detection.
    compaction_taken: Mutex<Option<Moment>>,
    /// The agent reported its context compacted or replaced, for the reader to tell detection.
    context_changed: AtomicBool,
    /// The process group detection last found the pane's agent in, zero for none: written by the
    /// reader, read by a connection judging who sent a report.
    agent_group: AtomicU32,
    agent_pid: AtomicU32,
    handed_prompt: OnceLock<PromptInput>,
    agent_pid_last: AtomicU32,
    agent_group_last: AtomicU32,
    /// When the writer last wrote input to the program.
    typed: Mutex<Typed>,
    written_input: Mutex<unread::Writes>,
    begun: Begun,
    directories_said: AtomicU64,
    /// When the pane's PTY last accepted interactive or programmatic input, in ms since Unix
    /// epoch; zero until input has been accepted.
    last_input_at_ms: AtomicU64,
    reading: Round,
    unwritten: Unwritten,
}

#[derive(Debug)]
struct InputQueue {
    sender: SyncSender<Stamped>,
    held_for_handoff: bool,
}

/// The old writer stays parked until the handoff either commits or rolls back.
#[derive(Debug)]
pub(crate) struct ParkedWriter {
    io: Arc<PaneIo>,
    retire: Option<Sender<()>>,
}

impl ParkedWriter {
    pub(crate) fn retire(mut self) {
        if let Some(retire) = self.retire.take() {
            let _ = retire.send(());
        }
    }
}

impl Drop for ParkedWriter {
    fn drop(&mut self) {
        if self.retire.is_some() {
            self.io.input_queue().held_for_handoff = false;
        }
    }
}

#[derive(Debug)]
pub(crate) struct HandedResume {
    pub(crate) report: proto::handoff::ProgramResume,
    pub(crate) pending_fd: Option<OwnedFd>,
}

/// When input was last written to a pane's program.
#[derive(Debug, Default)]
struct Typed {
    /// Any typed input, for detection to tell its echo from the program's own output.
    input: Option<Moment>,
    /// When input that could be somebody's prompt was last queued, which is before it is written:
    /// whoever sent it is answered in between.
    queued: Option<Moment>,
    /// Typed input that could be a prompt: any but the pointer's.
    prompted: Option<Moment>,
    /// The `prompted` of the last chore the agent was seen to take.
    chore_taken: Option<Moment>,
    /// Text somebody other than the doorbell typed. The doorbell presses Return again over its
    /// ring only while nobody has, since the screen may not show it yet.
    someones_text: Option<Moment>,
    /// Who typed the last input that could be a prompt.
    by: TypedBy,
    direct_submission: Option<Moment>,
    /// Who typed what started the agent's current turn, as it started; none for a turn nothing
    /// typed started, as a finished background task starts one in Claude Code.
    turn: Option<TypedBy>,
    /// When that turn started.
    turn_at: Option<Moment>,
    /// The same in milliseconds since the Unix epoch, as a pane's record has times. None for a
    /// turn that started under the daemon that handed the pane over.
    turn_at_ms: Option<u64>,
    /// How many turns have started, which tells one from the next.
    turns: u64,
    /// When the agent's harness said it began compacting its context by itself, for a turn that
    /// starts soon after with nothing typed to take as a chore.
    compacting: Option<Moment>,
}

/// Who typed a pane's input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TypedBy {
    /// Somebody: a person, or a `pane send`.
    #[default]
    Someone,
    /// The doorbell's thread, for somebody's work: a wake, the prompt a compaction is followed
    /// by, its Return pressed again, or a ring taken back.
    Doorbell,
    /// A chore of the daemon's own (`Input::Chore`): a rename, a compaction.
    Chore,
}

impl TypedBy {
    /// Whether Zeno typed it rather than somebody.
    pub(crate) fn is_zenos(self) -> bool {
        self != TypedBy::Someone
    }
}

/// How soon after something is typed the agent going to work is taken for that line's turn
/// rather than one of its own: an agent takes a line it is typed in well under this.
const TYPED_TURN: Duration = Duration::from_secs(10);

/// The process a pane runs, usually a shell - an agent in its place in the foreground is still
/// there, and the shell there instead means it has left - when this daemon took it on, and when
/// it last drew anything.
#[derive(Debug)]
struct Begun {
    shell: Option<i32>,
    at: clock::Both,
    /// When the program last wrote output, in milliseconds after `at`, plus one; zero before it
    /// has written any. Stored per chunk, so atomic rather than behind a lock.
    drawn: AtomicU64,
    /// The same by the machine's clock, which in a release build `drawn` is.
    #[cfg(debug_assertions)]
    machine_drawn: AtomicU64,
    /// When a restart last typed the agent's resume, encoded as `drawn` is.
    resumed: AtomicU64,
    /// Whether the pane was already at rest, under the daemon that handed it over.
    at_rest: bool,
}

impl Begun {
    fn new(shell: Option<i32>, at_rest: bool) -> Begun {
        Begun {
            shell,
            at_rest,
            at: clock::both(),
            drawn: AtomicU64::new(0),
            #[cfg(debug_assertions)]
            machine_drawn: AtomicU64::new(0),
            resumed: AtomicU64::new(0),
        }
    }

    fn drew(&self, at: clock::Both) {
        mark(&self.drawn, at.daemon.saturating_duration_since(self.at.daemon));
        #[cfg(debug_assertions)]
        mark(&self.machine_drawn, at.machine.saturating_duration_since(self.at.machine));
    }

    fn machine_drawn(&self) -> &AtomicU64 {
        #[cfg(debug_assertions)]
        return &self.machine_drawn;
        #[cfg(not(debug_assertions))]
        return &self.drawn;
    }

    fn typed_resume(&self, at: Moment) {
        mark(&self.resumed, at.saturating_duration_since(self.at.daemon));
    }
}

fn mark(mark: &AtomicU64, since: Duration) {
    let since_ms = u64::try_from(since.as_millis()).unwrap_or(u64::MAX - 1);
    mark.store(since_ms + 1, Ordering::Relaxed);
}

fn marked(mark: &AtomicU64) -> Option<Duration> {
    mark.load(Ordering::Relaxed).checked_sub(1).map(Duration::from_millis)
}

/// A count of changes to a pane's bridge - attached, detached, credited, closed - that a reader
/// waiting for credit sleeps on. Its own lock, apart from the pane's, so the reader waits holding
/// neither.
#[derive(Debug, Default)]
struct Flow {
    changes: Mutex<u64>,
    changed: Condvar,
}

impl Flow {
    fn seen(&self) -> u64 {
        *poison::lock(&self.changes, "daemon.pane.flow")
    }

    fn change(&self) {
        *poison::lock(&self.changes, "daemon.pane.flow") += 1;
        self.changed.notify_all();
    }

    /// Sleeps until something changes after `seen`, or `deadline`. False at the deadline.
    fn wait(&self, seen: u64, deadline: Moment) -> bool {
        let _away = settle::away();
        let mut changes = poison::lock(&self.changes, "daemon.pane.flow");
        while *changes == seen {
            let left = deadline.saturating_duration_since(clock::now());
            if left.is_zero() {
                return false;
            }
            changes = self
                .changed
                .wait_timeout(changes, clock::nap(left))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl PaneIo {
    pub(crate) fn program_resume(&self, reopening: bool) -> Option<program_resume::Record> {
        self.check_resume_launch();
        poison::lock(&self.program_resume, "daemon.pane.program_resume").record(reopening)
    }

    pub(crate) fn program_resume_handoff(&self) -> io::Result<Option<HandedResume>> {
        let pending = poison::lock(&self.pending_resume, "daemon.pane.pending_resume");
        let Some(live) = poison::lock(&self.program_resume, "daemon.pane.program_resume").handoff()
        else {
            return Ok(None);
        };
        let (state, body) =
            poison::lock(&self.osc_framing, "daemon.pane.osc_framing").clone().into_parts();
        let framing = proto::handoff::program_resume::Framing { state: i32::from(state), body };
        let (pending, link) = match pending.as_ref().map(program_resume::Pending::carry) {
            Some((state, link)) => (Some(state), Some(link.try_clone_to_owned()?)),
            None => (None, None),
        };
        Ok(Some(HandedResume {
            report: proto::handoff::ProgramResume {
                live: Some(live),
                framing: Some(framing),
                pending,
            },
            pending_fd: link,
        }))
    }

    fn check_resume_launch(&self) {
        let mut pending = poison::lock(&self.pending_resume, "daemon.pane.pending_resume");
        let Some(launch) = pending.as_ref() else { return };
        let received = launch.received_pid();
        if received.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock) {
            return;
        }
        let launch = pending.take().expect("the launch is pending");
        let Ok(pid) = received else { return };
        let Some(uid) = program_resume::uid() else { return };
        let Some(session) = pty::session_of(self.master.as_fd()) else { return };
        let Some(owner) = program_resume::Owner::of(pid, session, uid) else { return };
        let changed = poison::lock(&self.program_resume, "daemon.pane.program_resume")
            .launched(owner, launch.record());
        drop(pending);
        if changed && let Some(persister) = &self.persister {
            persister.changed();
        }
    }

    pub(crate) fn harness_resume(&self, takes_precedence: bool) {
        let changed = poison::lock(&self.program_resume, "daemon.pane.program_resume")
            .harness(takes_precedence);
        if changed && let Some(persister) = &self.persister {
            persister.changed();
        }
    }

    pub(crate) fn detected_harness_resume(&self, takes_precedence: bool) {
        if self.agent_group().map(u32::cast_signed) == self.foreground_group() {
            self.harness_resume(takes_precedence);
        }
    }
    /// Hands the pane's scrollback to be written to disk, unless what was last handed over is
    /// what the screen still holds. Returns how long the pane's lock was held to read it.
    pub(crate) fn save_scrollback(&self, pane: &str) -> Duration {
        let Some((saved, read)) = self.read_scrollback(pane) else { return Duration::ZERO };
        if let Some(scrollback) = &self.scrollback {
            scrollback.save(pane, saved);
        }
        read
    }

    /// The pane's scrollback and how long reading it held the pane's lock, or none when saving
    /// is off or the screen holds what was last read to be saved.
    fn read_scrollback(&self, pane: &str) -> Option<(Saved, Duration)> {
        let scrollback = self.scrollback.as_ref().filter(|files| files.store().on())?;
        let began = clock::machine_now();
        let saved = {
            let screen = self.screen();
            let holds = (screen.content_seq(), scrollback.store().switched());
            let mut on_disk = poison::lock(&self.scrollback_saved, "daemon.pane.scrollback_saved");
            if *on_disk == Some(holds) {
                return None;
            }
            *on_disk = Some(holds);
            let grid = Grid::from_bits(self.grid.load(Ordering::Relaxed));
            Saved { cols: grid.cols, rows: grid.rows, text: screen.history_text() }
        };
        let read = began.elapsed();
        log::debug(
            "daemon.pane.scrollback_saved",
            fields! {
                "pane" => pane,
                "text_bytes" => saved.text.len(),
                "read_us" => read.as_micros(),
            },
        );
        Some((saved, read))
    }

    pub(crate) fn screen(&self) -> MutexGuard<'_, Screen> {
        poison::lock(&self.screen, "daemon.pane.screen")
    }

    pub(crate) fn bracketed_paste(&self) -> bool {
        self.screen().terminal().mode(zeno_vt::Mode::BRACKETED_PASTE)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn mark_closed(&self) {
        let _written = self.written_input();
        self.closed.store(true, Ordering::Release);
    }

    pub(crate) fn reset_detection(&self) {
        self.reset_detection.store(true, Ordering::Release);
    }

    /// What the pane's agent says about its own state: its reader hands it to detection at once.
    pub(crate) fn report_state(&self, agent: String, state: zeno_detect::State) {
        settle::handed_off();
        *poison::lock(&self.self_report, "daemon.pane.self_report") = Some((agent, state));
        self.hold.nudge();
    }

    /// A Return or Esc somebody typed is about to be written: its reader tells detection at once.
    pub(crate) fn answering(&self) {
        settle::handed_off();
        self.answered.store(true, Ordering::Release);
        self.hold.nudge();
    }

    /// Has the reader go round, detecting at once when `look`.
    #[cfg(debug_assertions)]
    pub(crate) fn visit_reader(&self, look: bool) -> u64 {
        let asked = self.reading.ask(look);
        self.hold.nudge();
        asked
    }

    #[cfg(debug_assertions)]
    pub(crate) fn reader_came_round(&self, asked: u64) -> bool {
        self.reading.came_round(asked) || self.hold.is_held()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn has_written(&self) -> bool {
        self.unwritten.is_done()
    }

    fn take_answered(&self) -> bool {
        self.answered.swap(false, Ordering::AcqRel)
    }

    /// The agent took a compaction the daemon typed: its reader tells detection at once, which
    /// reads the pane working until the compaction has run ([`zeno_detect::Detector::compacting`]).
    pub(crate) fn compaction_taken(&self) {
        settle::handed_off();
        let typed = poison::lock(&self.typed, "daemon.pane.typed").prompted;
        *poison::lock(&self.compaction_taken, "daemon.pane.compaction_taken") =
            Some(typed.unwrap_or_else(clock::now));
        self.hold.nudge();
    }

    /// The agent reported its context compacted or replaced: its reader tells detection at once.
    pub(crate) fn context_changed(&self) {
        settle::handed_off();
        self.context_changed.store(true, Ordering::Release);
        self.hold.nudge();
    }

    fn take_self_report(&self) -> Option<(String, zeno_detect::State)> {
        poison::lock(&self.self_report, "daemon.pane.self_report").take()
    }

    pub(crate) fn record_accepted_input(&self, at_ms: u64) {
        self.last_input_at_ms.fetch_max(at_ms.max(1), Ordering::Release);
    }

    /// When the pane's PTY last accepted interactive or programmatic input, if ever.
    pub(crate) fn last_input_at_ms(&self) -> Option<u64> {
        Some(self.last_input_at_ms.load(Ordering::Acquire)).filter(|&ms| ms != 0)
    }

    /// Notes typed input written at `at`; `by` is who typed it, none for the pointer's, which is
    /// echoed like any but prompts nobody, so a pointer moved over an agent after a ring leaves
    /// the ring's turn the doorbell's.
    pub(crate) fn wrote_input(&self, at: Moment, someones_text: bool, by: Option<TypedBy>) {
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        typed.input = Some(at);
        if let Some(by) = by {
            typed.prompted = Some(at);
            typed.by = by;
            if by.is_zenos() {
                typed.direct_submission = None;
            }
        }
        if someones_text {
            typed.someones_text = Some(at);
        }
    }

    pub(crate) fn submitted_directly(&self, at: Moment) {
        poison::lock(&self.typed, "daemon.pane.typed").direct_submission = Some(at);
    }

    pub(crate) fn direct_submission_since(&self, since: Option<Moment>) -> bool {
        let now = clock::now();
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        typed.direct_submission.is_some_and(|at| {
            since.is_none_or(|since| at > since) && now.saturating_duration_since(at) < TYPED_TURN
        })
    }

    /// Who typed what a turn starting now started with: the last thing typed, a moment ago. None
    /// when nothing was.
    pub(crate) fn typed_just_now(&self, now: Moment) -> Option<TypedBy> {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        let recent =
            typed.prompted.is_some_and(|at| now.saturating_duration_since(at) < TYPED_TURN);
        recent.then_some(typed.by)
    }

    /// Notes that the agent's turn starts now, saying who typed what started it.
    pub(crate) fn turn_started(&self, now: Moment) -> Option<TypedBy> {
        let by = self.typed_just_now(now);
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        let compacting = typed
            .compacting
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) < TYPED_TURN);
        let by = match by {
            None if compacting => Some(TypedBy::Chore),
            by => by,
        };
        typed.turn = by;
        typed.turn_at = Some(now);
        typed.turn_at_ms = Some(clock::now_ms());
        typed.turns += 1;
        by
    }

    /// Notes that the agent's harness began compacting its context by itself, as Claude Code does
    /// when idle long enough. That turn is a chore, not the agent going to work, and the harness
    /// may say so before the screen shows the turn begin or after: a turn nothing typed started
    /// that began a moment ago is it, and otherwise the next turn to start with nothing typed is.
    /// A moment is [`TYPED_TURN`], the bound that pairs typed input with the turn it starts. A turn
    /// that began longer ago, or that somebody typed, is one the compaction came in the middle of.
    pub(crate) fn compacting_by_itself(&self, now: Moment) {
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        let just_began =
            typed.turn_at.is_some_and(|at| now.saturating_duration_since(at) < TYPED_TURN);
        if typed.turn.is_none() && just_began {
            typed.turn = Some(TypedBy::Chore);
        }
        // Kept either way: the turn that began a moment ago may have been another, already over.
        typed.compacting = Some(now);
    }

    /// How many turns the agent has started, which tells its current or last turn from the next.
    pub(crate) fn turn_serial(&self) -> u64 {
        poison::lock(&self.typed, "daemon.pane.typed").turns
    }

    /// Who gave the prompt an agent's hook reports now: the turn it starts, if the screen showed
    /// that turn begin after the last thing typed, and else the last thing typed. A harness can
    /// show a command-delivered turn before its prompt hook reports it, so the turn has already
    /// taken the wake by then.
    pub(crate) fn prompted_by(&self, now: Moment) -> Option<TypedBy> {
        let typed_by = self.typed_just_now(now);
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        let recent =
            |at: Option<Moment>| at.filter(|at| now.saturating_duration_since(*at) < TYPED_TURN);
        match recent(typed.turn_at) {
            Some(turn_at) if recent(typed.prompted).is_none_or(|prompted| prompted <= turn_at) => {
                typed.turn
            }
            _ => typed_by,
        }
    }

    /// Who typed what started the agent's current turn, or its last one.
    pub(crate) fn turn_typed_by(&self) -> Option<TypedBy> {
        poison::lock(&self.typed, "daemon.pane.typed").turn
    }

    /// Whether the agent's current turn, or its last one, was only a chore: a chore started it and
    /// nothing but chores has been typed since, which the agent could have gone on to in the same
    /// turn.
    pub(crate) fn turn_is_only_a_chore(&self) -> bool {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        let typed_since =
            typed.prompted.zip(typed.turn_at).is_some_and(|(prompted, began)| prompted > began);
        typed.turn == Some(TypedBy::Chore) && !(typed_since && typed.by != TypedBy::Chore)
    }

    /// Who typed what started the agent's current turn, and how long ago it started, for the
    /// daemon the pane is handed to.
    pub(crate) fn carried_turn(&self, now: Moment) -> (Option<TypedBy>, Option<Duration>) {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        (typed.turn, typed.turn_at.map(|at| now.saturating_duration_since(at)))
    }

    /// Goes on from the turn the daemon that handed the pane over said: [`Self::carried_turn`].
    pub(crate) fn resume_turn(&self, by: Option<TypedBy>, at: Option<Moment>) {
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        (typed.turn, typed.turn_at) = (by, at);
        typed.turns = u64::from(by.is_some() || at.is_some());
    }

    fn queued_input(&self, at: Moment) {
        poison::lock(&self.typed, "daemon.pane.typed").queued = Some(at);
    }

    /// How much longer the agent, at rest since `rest_since_ms`, may yet start a turn on what was
    /// last typed. None once that turn has been and gone, or [`TYPED_TURN`] has passed without
    /// one since both the typing and the rest: a harness keeps what is typed at work until then.
    pub(crate) fn typed_turn_due_in(
        &self,
        rest_since_ms: u64,
        now: Moment,
        now_ms: u64,
    ) -> Option<Duration> {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        let queued_at = typed.queued?;
        // The reader counts a turn before the pane's record says the agent works, so the rest on
        // record can still be the one the turn ended.
        let turn_over = typed.turn_at.is_some_and(|began| began > queued_at)
            && typed.turn_at_ms.is_some_and(|began_ms| rest_since_ms > began_ms);
        // A clock set back dates the rest in the future, and the typing's own time bounds the wait.
        let since_rest =
            now_ms.checked_sub(rest_since_ms).map_or(Duration::MAX, Duration::from_millis);
        let since_typed = now.saturating_duration_since(queued_at);
        let left = TYPED_TURN.saturating_sub(since_typed.min(since_rest));
        (!turn_over && !left.is_zero()).then_some(left)
    }

    pub(crate) fn written_input(&self) -> MutexGuard<'_, unread::Writes> {
        poison::lock(&self.written_input, "daemon.pane.written_input")
    }

    pub(crate) fn input_at(&self) -> Option<Moment> {
        poison::lock(&self.typed, "daemon.pane.typed").input
    }

    /// The agent took a rename Zeno typed. The wait for the pane to go quiet is for whoever may
    /// still be typing, and nobody is unless something else was typed since.
    pub(crate) fn chore_taken(&self) {
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        if typed.by == TypedBy::Chore {
            typed.chore_taken = typed.prompted;
        }
    }

    /// When input that could be a prompt was last typed or sent: any but the pointer's, and none
    /// if that was a chore the agent has taken ([`Self::chore_taken`]).
    pub(crate) fn prompted_at(&self) -> Option<Moment> {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        typed.prompted.filter(|_| typed.prompted != typed.chore_taken)
    }

    /// When the program last wrote output.
    pub(crate) fn drawn_at(&self) -> Option<Moment> {
        marked(&self.begun.drawn).map(|since| self.begun.at.daemon + since)
    }

    /// When the program last wrote output, by the machine's clock.
    pub(crate) fn machine_drawn_at(&self) -> Option<Instant> {
        marked(self.begun.machine_drawn()).map(|since| self.begun.at.machine + since)
    }

    pub(crate) fn someone_typed_at(&self) -> Option<Moment> {
        poison::lock(&self.typed, "daemon.pane.typed").someones_text
    }

    pub(crate) fn take_detection_reset(&self) -> bool {
        self.reset_detection.swap(false, Ordering::AcqRel)
    }

    /// How many bytes of input wait in the pane's terminal for its program to read, when the
    /// terminal will say ([`pty::queued`]).
    pub(crate) fn unread_bytes(&self) -> Option<u32> {
        pty::queued(self.master.as_fd()).ok().map(|queued| queued.bytes)
    }

    /// The process group holding the pane's terminal, when it says.
    pub(crate) fn foreground_group(&self) -> Option<i32> {
        pty::foreground_group(self.master.as_fd())
    }

    pub(crate) fn shell(&self) -> Option<i32> {
        self.begun.shell
    }

    /// The process group detection last found the pane's agent in.
    pub(crate) fn agent_group(&self) -> Option<u32> {
        Some(self.agent_group.load(Ordering::Acquire)).filter(|&group| group != 0)
    }

    pub(crate) fn set_agent_group(&self, group: Option<u32>) {
        if let Some(group) = group {
            self.agent_group_last.store(group, Ordering::Release);
        }
        self.agent_group.store(group.unwrap_or(0), Ordering::Release);
    }

    /// The process detection last found the pane's foreground agent as.
    pub(crate) fn agent_pid(&self) -> Option<u32> {
        Some(self.agent_pid.load(Ordering::Acquire)).filter(|&pid| pid != 0)
    }

    pub(crate) fn set_agent_pid(&self, pid: Option<u32>) {
        self.agent_pid.store(pid.unwrap_or(0), Ordering::Release);
        if let Some(pid) = pid {
            self.agent_pid_last.store(pid, Ordering::Release);
        }
    }

    pub(crate) fn prompt_input(&self) -> PromptInput {
        let typed = poison::lock(&self.typed, "daemon.pane.typed");
        let foreground_group = self.foreground_group();
        let agent = if let Some(pid) = self.agent_pid() {
            i32::try_from(pid).ok().and_then(pty::process_started).map(|started| (pid, started))
        } else {
            self.handed_prompt
                .get()
                .filter(|saved| saved.foreground_group == foreground_group)
                .and_then(|saved| saved.agent)
        };
        PromptInput {
            last_input: typed.input,
            someone_typed: typed.someones_text,
            foreground_group,
            agent,
        }
    }

    pub(crate) fn adopt_prompt_input(&self, saved: PromptInput) {
        let mut typed = poison::lock(&self.typed, "daemon.pane.typed");
        (typed.input, typed.someones_text) = (saved.last_input, saved.someone_typed);
        let _ = self.handed_prompt.set(saved);
    }

    /// Detection may still be identifying the process after handoff. The inherited prompt
    /// belongs to it only while the same process is alive and its terminal group is in front.
    pub(crate) fn matches_prompt_agent(&self, pid: u32) -> bool {
        if let Some(found) = self.agent_pid() {
            return found == pid;
        }
        self.handed_prompt.get().is_some_and(|saved| {
            saved.foreground_group.is_some()
                && saved.foreground_group == self.foreground_group()
                && saved.agent.is_some_and(|(old_pid, started)| {
                    old_pid == pid
                        && i32::try_from(pid).ok().and_then(pty::process_started) == Some(started)
                })
        })
    }

    /// The process the pane's agent was last found as, which outlives the agent: a crash report
    /// names the process it is about.
    pub(crate) fn agent_pid_last(&self) -> Option<u32> {
        Some(self.agent_pid_last.load(Ordering::Acquire)).filter(|&pid| pid != 0)
    }

    /// How long ago an agent was last started in the pane, as far as this daemon knows: when it
    /// took the pane on, or when a restart typed the agent's resume there. Forever, in a pane
    /// that was handed over at rest.
    pub(crate) fn since_agent_started(&self) -> Duration {
        match marked(&self.begun.resumed) {
            None if self.begun.at_rest => Duration::MAX,
            resumed => clock::since(self.begun.at.daemon + resumed.unwrap_or_default()),
        }
    }

    pub(crate) fn grid(&self) -> Grid {
        Grid::from_bits(self.grid.load(Ordering::Acquire))
    }

    /// Larger for the pane resized more recently, and zero for one never resized.
    pub(crate) fn resized(&self) -> u64 {
        self.resized.load(Ordering::Relaxed)
    }

    /// Applies what the app last said to the pane's terminal, unless it has something newer.
    pub(crate) fn settle(&self, settled: &Settled) {
        let Some(settling) = self.screen().settle(settled) else { return };
        poison::lock(&self.encoding, "daemon.pane.encoding")
            .set_scroll_multiplier(settled.scroll_multiplier);
        if let Some(report) = settling.report {
            self.queue(Input::Reply(report.to_vec()));
        }
        if let Err(error) = settling.scrollback {
            log::warn(
                "daemon.pane.scrollback_unchanged",
                fields! {
                    "serial" => self.serial,
                    "error" => error,
                    "impact" => "this pane keeps the history limit it had; new panes get the \
                                 new one",
                },
            );
        }
    }

    /// Queues something for the program to read. False when the queue is full, the pane has
    /// gone, or it is refusing typed input while its agent restarts; the caller decides whether
    /// that is worth saying. Pointer input for a program that has stopped reading is taken and
    /// dropped ([`Discards::went_stuck`]).
    pub(crate) fn queue(&self, input: Input) -> bool {
        self.queue_with_receipt(input, None)
    }

    pub(crate) fn queue_with_receipt(&self, input: Input, receipt: Option<Receipt>) -> bool {
        if matches!(input, Input::Reply(_) | Input::Focus(_))
            && self.discards.is_restarting()
            && self.shell().is_some_and(|shell| self.foreground_group() == Some(shell))
        {
            return true;
        }
        match self.discards.admit(&input) {
            Admitted::Stamped(seq) => {
                if input.counts_as_accepted_input() {
                    self.queued_input(clock::now());
                }
                self.send(Stamped::new(seq, input, receipt))
            }
            Admitted::Counted(seq) => {
                self.send(Stamped::counted_only(seq, input));
                true
            }
            Admitted::Dropped => true,
            Admitted::Refused => false,
        }
    }

    pub(crate) fn holds_first_prompt(&self) -> bool {
        self.first_prompt_held.load(Ordering::Acquire)
    }

    pub(crate) fn set_first_prompt_held(&self, held: bool) {
        if held != self.holds_first_prompt() {
            self.first_prompt_held.store(held, Ordering::Release);
        }
    }

    /// Queues the line a restart types, while the pane refuses everybody else's.
    pub(crate) fn queue_restart_line(&self, input: Input) -> bool {
        self.send(Stamped::new(self.discards.stamp(), input, None))
    }

    pub(crate) fn resume_typed(&self) {
        self.begun.typed_resume(clock::now());
    }

    fn input_queue(&self) -> MutexGuard<'_, InputQueue> {
        poison::lock(&self.input, "daemon.pane.input_queue")
    }

    pub(crate) fn input_held_for_handoff(&self) -> bool {
        self.input_queue().held_for_handoff
    }

    fn send(&self, stamped: Stamped) -> bool {
        let queue = self.input_queue();
        !queue.held_for_handoff && self.enqueue(&queue, stamped)
    }

    fn enqueue(&self, queue: &InputQueue, stamped: Stamped) -> bool {
        self.unwritten.queued();
        match queue.sender.try_send(stamped) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                let _unqueued = self.unwritten.taking();
                false
            }
        }
    }

    pub(crate) fn discards(&self) -> &Discards {
        &self.discards
    }

    /// Empties what the program has yet to read: the daemon's queue for it, the write under
    /// way included, then the terminal's own.
    pub(crate) fn flush_input(&self) -> io::Result<()> {
        let mut written = self.written_input();
        self.discards.discard_all();
        pty::flush_input(self.master.as_fd())?;
        written.flushed();
        Ok(())
    }

    /// How many times a program in the pane has said which directory it is in (OSC 7), which a
    /// shell with Ghostty's integration does each time it draws its prompt.
    pub(crate) fn directories_said(&self) -> u64 {
        self.directories_said.load(Ordering::Acquire)
    }

    /// Waits for the pane's bridge to have room for more output, for at most `grace`, holding no
    /// lock while it waits. Returns at once with no bridge attached, or one already behind; past
    /// the grace the output goes on, and the bridge falls behind.
    ///
    /// This is what lets a burst reach a surface that keeps up whole, as Ghostty's own reader
    /// waits for its parser: the program is slowed to the bridge's pace instead of the bridge
    /// missing output. A bridge that has stopped reading holds the program only for the grace.
    fn wait_for_room(&self, grace: Duration) {
        let deadline = clock::now() + grace;
        loop {
            // Read before looking, so a change between the look and the sleep ends the sleep.
            let seen = self.flow.seen();
            if !self.screen().bridge_is_full() || !self.flow.wait(seen, deadline) {
                return;
            }
        }
    }

    /// Output for the pane, from its program or on its behalf: to its bridge and its terminal,
    /// then the modes it left read out for the writer.
    /// `progress` is an OSC 9 payload that arrived in `bytes`.
    fn output(&self, bytes: &[u8], shell: Option<i32>, progress: Option<&str>) -> Vec<Happened> {
        let mut screen = self.screen();
        if let Some(progress) = progress {
            screen.set_progress(progress);
        }
        if screen.program_status.watching_for_next_job() {
            screen.program_status.observe_foreground(shell, self.foreground_group(), false);
        }
        let before = screen.program_status.generation();
        let happened = self.output_locked(&mut screen, bytes);
        let status = &mut screen.program_status;
        if status.generation() != before && (status.has_active() || status.watching_for_next_job())
        {
            status.observe_active_output(shell, self.foreground_group());
        }
        happened
    }

    fn output_locked(&self, screen: &mut Screen, bytes: &[u8]) -> Vec<Happened> {
        let mut happened = screen.output(bytes);
        let mut encoding = poison::lock(&self.encoding, "daemon.pane.encoding");
        if encoding.refresh(screen.terminal()) {
            happened.push(Happened::ShiftCapture(encoding.shift_capture()));
        }
        happened
    }

    /// Resets the pane's terminal and its surface's, as Ghostty's `reset` does. The program is
    /// not told. Not while the pane is held for a handoff, as [`PaneIo::resize`] says.
    pub(crate) fn reset(&self) {
        let mut screen = self.screen();
        if !self.deferred_while_held(Performed::Reset) {
            drop(self.output_locked(&mut screen, b"\x1bc"));
        }
    }

    /// Clears the pane's screen as Ghostty's clear_screen does, for the key that asked. Not while
    /// the pane is held for a handoff, as [`PaneIo::resize`] says.
    pub(crate) fn clear_screen(&self, key: Option<&OwnedKey>) -> Cleared {
        let mut screen = self.screen();
        let clear = Performed::ClearScreen { key: key.cloned() };
        if self.deferred_while_held(clear) {
            return Cleared::Deferred;
        }
        screen.clear_screen()
    }

    /// Records `what` to be done if the handoff holding the pane fails. Called under the pane's
    /// lock; false, and nothing recorded, when the pane is not held.
    fn deferred_while_held(&self, what: Performed) -> bool {
        if !self.hold.is_held() {
            return false;
        }
        poison::lock(&self.deferred, "daemon.pane.deferred").performed.push(what);
        log::debug(
            "daemon.handoff.deferred",
            fields! { "serial" => self.serial, "what" => "perform" },
        );
        true
    }

    /// What was asked of the pane while it was held, for a handoff that succeeded to say it
    /// dropped: the new daemon's terminal was rebuilt without it.
    pub(crate) fn dropped_at_handoff(&self) -> Vec<Performed> {
        let _screen = self.screen();
        std::mem::take(&mut poison::lock(&self.deferred, "daemon.pane.deferred").performed)
    }

    /// Attaches a bridge to the pane, at `grid` when it says one.
    pub(crate) fn attach(
        &self,
        bridge: Bridge,
        grid: Option<Grid>,
        takeover: bool,
    ) -> Result<(), Refusal> {
        let mut screen = self.screen();
        // Checked under the pane's lock, which the hang-up takes after setting the flag: a
        // bridge either sees the pane closed here, or is registered in time to be detached.
        if self.is_closed() {
            return Err(
                bridge.refused(proto::AttachRefusal::PaneClosed, "the pane has closed".to_string())
            );
        }
        if let Some(grid) = grid.filter(|&grid| grid != self.grid()) {
            self.resize_locked(&mut screen, grid);
        }
        let attached = screen.attach(bridge, takeover);
        drop(screen);
        self.flow.change();
        attached
    }

    pub(crate) fn detach(&self, bridge: u64) {
        self.screen().detach(bridge);
        self.flow.change();
    }

    pub(crate) fn acknowledge(&self, bridge: u64, bytes: u64) {
        self.screen().acknowledge(bridge, bytes);
        self.flow.change();
    }

    /// Tells the pane's bridge why the pane is going, and lets go of it. What is returned says
    /// when the bridge has been told, for a daemon about to exit.
    pub(crate) fn close(&self, reason: proto::DetachReason) -> Option<Written> {
        let written = self.screen().close(reason);
        self.flow.change();
        written
    }

    /// Refuses new input once the barrier is queued, so every accepted write drains before
    /// the handoff captures the old prompt.
    pub(crate) fn park_writer(self: &Arc<Self>, within: Duration) -> Option<ParkedWriter> {
        let (parked, wait) = std::sync::mpsc::channel();
        let (retire, resume) = std::sync::mpsc::channel();
        {
            let mut queue = self.input_queue();
            let barrier =
                Stamped::new(self.discards.stamp(), Input::HandoffWriter { parked, resume }, None);
            if queue.held_for_handoff || !self.enqueue(&queue, barrier) {
                return None;
            }
            queue.held_for_handoff = true;
        }
        let writer = ParkedWriter { io: Arc::clone(self), retire: Some(retire) };
        wait.recv_timeout(within).ok()?;
        Some(writer)
    }

    /// Stops the pane's reader once its terminal has everything the reader took from the PTY,
    /// so what the program writes next waits in the PTY for whoever reads it next. False when
    /// the reader did not stop `within`.
    pub(crate) fn hold_reader(&self, within: Duration) -> bool {
        self.hold.hold(within)
    }

    /// Lets the reader go on, and does what was asked of the pane while it was held.
    pub(crate) fn release_reader(&self) {
        let deferred = {
            let _screen = self.screen();
            self.hold.release();
            std::mem::take(&mut *poison::lock(&self.deferred, "daemon.pane.deferred"))
        };
        if let Some(grid) = deferred.resize {
            self.resize(grid);
        }
        for performed in deferred.performed {
            match performed {
                Performed::Reset => self.reset(),
                Performed::ClearScreen { key } => {
                    if let Some(sent) = Input::after_clear(self.clear_screen(key.as_ref()), key) {
                        self.queue(sent);
                    }
                }
            }
        }
    }

    /// What a daemon taking the pane over rebuilds its terminal from: a replay of it, at its
    /// size. Composed under the pane's lock, so the two agree.
    pub(crate) fn replay(&self) -> (Vec<u8>, Grid) {
        let screen = self.screen();
        (screen.replay(), self.grid())
    }

    fn carry(&self, detection: proto::handoff::Detection) {
        *poison::lock(&self.carried, "daemon.pane.carried") = Some(detection);
    }

    /// Where the pane's agent detection stood when its reader was held, for the daemon it is
    /// handed to.
    pub(crate) fn carried_detection(&self) -> Option<proto::handoff::Detection> {
        poison::lock(&self.carried, "daemon.pane.carried").take()
    }

    pub(crate) fn master(&self) -> BorrowedFd<'_> {
        self.master.as_fd()
    }

    /// The pane's program and its terminal, both at a new size. A pane keeps its last size
    /// when its bridge goes.
    ///
    /// Not while the pane is held for a handoff: its replay may already be composed at the old
    /// size, and the new daemon's terminal would disagree with the PTY both daemons share. The
    /// size waits for the handoff to fail; if it succeeds, the bridge is detached and attaches
    /// again with its size.
    pub(crate) fn resize(&self, grid: Grid) {
        let mut screen = self.screen();
        if self.hold.is_held() {
            poison::lock(&self.deferred, "daemon.pane.deferred").resize = Some(grid);
            log::debug(
                "daemon.handoff.deferred",
                fields! { "serial" => self.serial, "what" => "resize" },
            );
            return;
        }
        if grid != self.grid() {
            self.resize_locked(&mut screen, grid);
        }
    }

    fn resize_locked(&self, screen: &mut Screen, grid: Grid) {
        poison::lock(&self.encoding, "daemon.pane.encoding").resize(grid);
        let resized = pty::set_size(self.master.as_fd(), grid)
            .map_err(|error| error.to_string())
            .and_then(|()| screen.resize(grid).map_err(|error| error.to_string()));
        match resized {
            Ok(()) => {
                self.grid.store(grid.to_bits(), Ordering::Release);
                self.resized.store(RESIZES.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                // A size is no event, so nothing else would tell the persister. Its lock is
                // taken last by everything that takes it, so taking it under the pane's is safe.
                if let Some(persister) = &self.persister {
                    persister.changed();
                }
            }
            Err(error) => {
                log::warn(
                    "daemon.pane.not_resized",
                    fields! {
                        "serial" => self.serial,
                        "error" => error,
                        "impact" => "the pane's program and its surface may disagree about its size \
                                     until the next resize",
                    },
                );
            }
        }
    }

    /// Sends what a write to the pane's terminal asked for where it goes: answers to the
    /// program, everything else to the session.
    fn dispatch(&self, happened: Vec<Happened>, heard: &mut Heard, reports: &Reports) {
        for happening in happened {
            match happening {
                // Dropped when the queue is full rather than waiting for the program to read:
                // the reader must never block on the program it is reading.
                Happened::Reply(bytes) => {
                    self.queue(Input::Reply(bytes));
                }
                // Every title write is sent, so one the queue drops is replaced by the next.
                Happened::Title(title) => {
                    reports.send(self.serial, Reported::Title(title));
                }
                Happened::Pwd(url) => {
                    self.directories_said.fetch_add(1, Ordering::AcqRel);
                    if let Some(directory) = effects::local_directory(&url, &heard.host) {
                        heard.reports_directory = true;
                        heard.moved_to(directory, self.serial, reports);
                    }
                }
                Happened::Shown(shown) => {
                    reports.send(self.serial, Reported::Shown(shown));
                }
                Happened::ShiftCapture(capture) => {
                    reports.send(self.serial, Reported::ShiftCapture(capture));
                }
                Happened::ProgramStatus(_) => unreachable!("handled by the terminal"),
            }
        }
    }
}

/// What was asked of a pane while a handoff held it.
#[derive(Debug, Default)]
struct Deferred {
    resize: Option<Grid>,
    performed: Vec<Performed>,
}

/// A binding the daemon performs on a pane's terminal.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Performed {
    Reset,
    /// With the key that asked, which the program is sent on the alternate screen.
    ClearScreen {
        key: Option<OwnedKey>,
    },
}

/// Names the binding and never the key's bytes, which are typed input and stay out of the log.
impl std::fmt::Debug for Performed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Performed::Reset => "Reset",
            Performed::ClearScreen { .. } => "ClearScreen",
        })
    }
}

#[derive(Debug)]
pub(crate) struct Pane {
    /// What the protocol says about this pane. The fields a restart needs are persisted from
    /// here (`persist.rs`); the rest are observations.
    pub(crate) record: proto::Pane,
    pub(crate) episodes: crate::episodes::Episodes,
    /// Tells this pane apart from a later pane given the same name.
    pub(crate) serial: u64,
    pub(crate) body: PaneBody,
    /// Whether it was quiet before its parent closed (`persist::Pane::quiet_before_orphaned`).
    pub(crate) quiet_before_orphaned: Option<bool>,
    /// The person took it over after its parent closed
    /// (`persist::Pane::kept_after_parent_closed`).
    pub(crate) kept_after_parent_closed: bool,
    /// Where it was when it was hidden (`persist::Pane::hidden_from`).
    pub(crate) hidden_from: Option<crate::persist::ClosedTab>,
}

#[derive(Debug)]
pub(crate) enum PaneBody {
    Terminal(Box<TerminalPane>),
    Canvas(Arc<crate::canvas::Canvas>),
    Conversation,
}

impl PaneBody {
    pub(crate) fn terminal(&self) -> Option<&TerminalPane> {
        match self {
            Self::Terminal(terminal) => Some(terminal),
            Self::Canvas(_) | Self::Conversation => None,
        }
    }

    pub(crate) fn canvas(&self) -> Option<&Arc<crate::canvas::Canvas>> {
        match self {
            Self::Canvas(canvas) => Some(canvas),
            Self::Terminal(_) | Self::Conversation => None,
        }
    }

    pub(crate) fn terminal_mut(&mut self) -> Option<&mut TerminalPane> {
        match self {
            Self::Terminal(terminal) => Some(terminal),
            Self::Canvas(_) | Self::Conversation => None,
        }
    }
}

impl TerminalPane {
    pub(crate) fn process_pid(&self) -> Option<u32> {
        self.process.and_then(|pid| u32::try_from(pid).ok())
    }
}

#[derive(Debug)]
pub(crate) struct TerminalPane {
    pub(crate) io: Arc<PaneIo>,
    pub(crate) close_after_turn: Option<CloseAfterTurn>,
    /// The write end of a pipe the reader and writer also poll. Dropping it ends them both,
    /// which is how a pane lets go of its master without closing a descriptor another thread
    /// is using.
    wake: OwnedFd,
    /// The pane's process, the leader of its own session.
    process: Option<i32>,
    /// Absent for a pane adopted from another daemon, which never reaps its original child here.
    reaping: Option<Arc<Reaping>>,
    /// Taken as the pane closes, when a reopen or a restart can bring it back: its scrollback is
    /// then worth saving as it goes.
    pub(crate) last_save: Option<LastSave>,
    pub(crate) turns: Turns,
    /// Statuses the pane reader could still have in a report queued before they were seen.
    pub(crate) seen_statuses: Vec<proto::ProgramStatus>,
    pub(crate) wait_declared_at: Option<Moment>,
    pub(crate) helper_launch: HelperLaunch,
    /// The pane's name and its agent's session name, kept in step. Not handed over: a daemon
    /// that took the pane over hears the session's name again from its next report.
    pub(crate) session_name: SessionName,
    /// The harness's id for the session its agent runs, as the agent reported it; forgotten when
    /// that agent leaves the pane. A wake reaches the session by it, through the command the
    /// agent's manifest names (`messages::command`).
    pub(crate) session_id: Option<String>,
    /// The process group that reported the live session or inherited its resume.
    pub(crate) session_group: Option<i32>,
    /// Whether the agent's harness has reported a prompt it accepted since the agent came to the
    /// pane, which is what lets a wake carry a message's text: only that word marks the message
    /// read. Forgotten when the agent leaves, and not handed over: a daemon that took the pane
    /// over carries no message until the harness says so again, in its next turn.
    pub(crate) confirms_prompts: bool,
    /// The session the context and cost in its record belong to, as its statusline named it, so
    /// a report about another session forgets them first. Not handed over or saved: a daemon
    /// that took the pane over learns it from the next report.
    pub(crate) context_session: Option<String>,
    /// The panes whose messages the agent has been given since its last turn ended, which are the
    /// ones it is answering in this turn. Cleared as a turn ends, not as one starts: a wake taken
    /// at a prompt is noted before the turn it starts is seen. A wait on a message from one of
    /// them, declared now, has nothing left to wait for. Not handed over or saved: a daemon that
    /// took the pane over loses only that shortcut.
    pub(crate) heard_from: HashSet<String>,
    /// What starts that session again after a restart, built when the session was reported;
    /// forgotten with it. Kept when a wake forgets the id: whether the session can be woken is
    /// a different question from whether it can be resumed.
    pub(crate) resume: Option<crate::persist::Resume>,
    /// The process group running one of the harness's helpers in place of the agent `resume` is
    /// for. The session is kept to be brought back only while that group has the terminal.
    pub(crate) helper_group: Option<i32>,
    /// The resume this pane came back without running, another pane having its session
    /// (`session::Session::gives_way`). Saved, and what restarting the pane's agent runs once no
    /// other pane has the session. Forgotten only when an agent starts here, since what a restart
    /// types can fail.
    pub(crate) gave_way: Option<crate::persist::Resume>,
    /// The resume of the agent that last left this pane, which the state file still holds
    /// (`session::RESUME_KEPT_AFTER_AGENT_LEFT`). Not handed over: a daemon that took the pane
    /// over saves it without one.
    pub(crate) resume_left: Option<ResumeLeft>,
    /// The resume of the agent that crashed in this pane, for as long as the pane's record says
    /// so (`proto::Pane::crash`): what restarting the pane's agent runs. Saved, but never run by
    /// a daemon that restores the pane, which nobody asked to start a crashed agent again.
    pub(crate) crash_resume: Option<crate::persist::Resume>,
    /// The agent that left this pane whose shell still owes how it ended.
    pub(crate) left_unsaid: Option<LeftUnsaid>,
    /// The harness of an agent that has reported its session and that detection has not found:
    /// what the pane's crash is of, if the agent dies before detection looks.
    pub(crate) unnamed_agent: Option<String>,
    /// The crash report still being looked for, while the record's crash says one is pending.
    pub(crate) crash_report: Option<crate::crash::ReportSearch>,
    /// The session a resume could not be built for, once that has been logged: later reports
    /// of the same session try again quietly.
    pub(crate) resume_missed: Option<String>,
    /// A compaction of its agent's context still to be typed, and where that context stands
    /// against `compact_at`. Not handed over: a daemon that took the pane over hears the
    /// context again from its next report.
    pub(crate) compaction: Compaction,
    /// The context generation a compaction reported its start in. A later prompt or state
    /// report takes precedence over that compaction's eventual idle.
    pub(crate) compaction_start_generation: Option<u64>,
    /// A line a plugin asked to have typed at the agent's prompt. Not handed over either.
    pub(crate) ready: crate::ready_line::Ready,
    /// The last dialog observed, including the notice marker a handoff carries.
    pub(crate) block: Option<Block>,
    /// When the pane's agent last started reading blocked, kept once it reads otherwise, for
    /// the dialog a key left unchanged to go on from ([`crate::effects::Reported::Agent`]).
    pub(crate) blocked_since_ms: Option<u64>,
    /// Working only while a key typed at its dialog may have answered it
    /// ([`crate::effects::Reported::Agent`]): the dialog still asks for the person until then.
    pub(crate) answering: bool,
    /// The variables its agent was restarted with, kept with each resume built for it until the
    /// agent leaves the pane other than by a restart (`persist::Resume::env`).
    pub(crate) restart_env: crate::persist::Environment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelperLaunch {
    Untracked,
    Starting,
    Failed,
}

/// Where the pane's agent stands on its turns, as they bear on what it waits on. Handed over
/// with the pane, since a daemon that took a pane over cannot tell either from its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::struct_field_names, reason = "reports_turns is the handoff's own name for it")]
#[expect(clippy::struct_excessive_bools, reason = "each is a separate fact about the turns")]
pub(crate) struct Turns {
    /// Whether the agent said what it waits on since its last turn ended, which keeps the wait
    /// past the end of the turn it was said in.
    pub(crate) wait_declared: bool,
    /// Whether the agent reports its own state, so that its own idle report ends its turns
    /// rather than detection's reading of the screen.
    pub(crate) reports_turns: bool,
    /// Whether what the agent waits on was read off its screen rather than said, which the
    /// screen alone then ends: not the end of a turn, which a hook can report before the screen
    /// says what still runs. Not handed over; a wait taken over is the agent's own, and lasts
    /// until a turn ends without it.
    pub(crate) wait_on_screen: bool,
    /// Whether the wait the agent declared was kept through a turn Zeno typed, a wake or a
    /// compaction, rather than said again. The agent may have been handed what it waited on
    /// inside that turn, as Claude Code hands it a finished background task, and then no later
    /// turn comes to end the wait; so a carried wait runs out (`messages/waits.rs`).
    pub(crate) wait_carried: bool,
    /// Which wait the agent holds, counted up each time one is declared or carried, so a wait
    /// that runs out or whose process exits is ended only if it is still the one held.
    pub(crate) wait_serial: u64,
    pub(crate) wait_started_ms: Option<u64>,
    /// When the process a wait until it exits names started, read as the wait was declared
    /// (`messages::Declared::process_started`). Not handed over: a daemon that takes the wait
    /// over tells only that the process has gone or become a zombie.
    pub(crate) wait_process_started: Option<u64>,
    /// Whether the agent had finished something nobody had seen when its turn started, or would
    /// have but for a wait, which is so again after a turn that was only a chore. Not handed over.
    pub(crate) finished_before: bool,
}

impl Default for Turns {
    /// Taken as said for a pane nothing has told this daemon about, so a wait lasts a turn too
    /// long rather than too short.
    fn default() -> Turns {
        Turns {
            wait_declared: true,
            reports_turns: false,
            wait_on_screen: false,
            wait_carried: false,
            wait_serial: 0,
            wait_started_ms: None,
            wait_process_started: None,
            finished_before: false,
        }
    }
}

/// A pane's process, as the daemon holding the pane knows it.
#[derive(Debug)]
pub(crate) enum Process {
    /// Started by this daemon, which waits for it and hears how it ended.
    Child(Child),
    /// Started by the daemon this one replaced, whose child it stays: the PTY closing is the
    /// only word of its end, and whoever adopts it when that daemon exits reaps it.
    Adopted(i32),
}

impl Process {
    pub(crate) fn pid(&self) -> i32 {
        match self {
            Process::Child(child) => child.id().cast_signed(),
            Process::Adopted(pid) => *pid,
        }
    }
}

/// What starts watching a pane.
pub(crate) struct Watching<'a> {
    pub(crate) ended: &'a Ended,
    pub(crate) reports: &'a Reports,
    pub(crate) host: &'a str,
    pub(crate) detecting: &'a Arc<Detecting>,
    pub(crate) persister: &'a Arc<Persister>,
    pub(crate) scrollback: &'a Arc<Saver>,
    /// Whether what the screen holds is what the pane's scrollback file holds: true of a pane
    /// just made or just restored, and not of one taken over from another daemon.
    pub(crate) scrollback_is_saved: bool,
    /// Whether the reader starts held, as a pane handed over is until the handoff commits.
    pub(crate) held: bool,
    /// Where a pane handed over had got to in detecting its agent.
    pub(crate) detection: Option<&'a proto::handoff::Detection>,
    /// Where a pane handed over had got to in its agent's turns.
    pub(crate) turns: Turns,
    pub(crate) resume_policy: &'a program_resume::Policy,
    pub(crate) program_resume: program_resume::Live,
    pub(crate) pending_resume: Option<program_resume::Pending>,
    pub(crate) osc_framing: zeno_detect::OscFraming,
}

/// Starts the thread that waits for a pane's child to end, and says how it ended.
fn reap(pid: i32, pane: String, serial: u64, ended: Ended) -> io::Result<Arc<Reaping>> {
    let reaping = Arc::new(Reaping::default());
    let waiter = Arc::clone(&reaping);
    std::thread::Builder::new()
        .name(format!("wait {pane}"))
        .spawn(move || {
            let status = wait(pid, &pane, &waiter);
            ended(serial, status);
        })
        .map(|_| reaping)
}

impl Pane {
    pub(crate) fn dialog(&self) -> Option<Block> {
        self.body
            .terminal()?
            .block
            .filter(|_| self.record.agent_state() == proto::AgentState::Blocked)
    }

    /// Starts watching `master`: a reader that feeds its output to `screen`, a writer for its
    /// input and, when the process is this daemon's child, a waiter that reaps it and says how
    /// it ended.
    ///
    /// With a child, the child ending is what ends the pane, even if a background job still
    /// holds the terminal. Otherwise the PTY closing is the only word there will be.
    #[expect(clippy::too_many_lines, reason = "most of it is the pane's struct, a field a line")]
    pub(crate) fn start(
        mut record: proto::Pane,
        serial: u64,
        master: OwnedFd,
        mut screen: Screen,
        grid: Grid,
        process: Option<Process>,
        watching: Watching<'_>,
    ) -> io::Result<Pane> {
        let child = matches!(process, Some(Process::Child(_)));
        let process = process.map(|process| process.pid());
        let mut detection = match watching.detection {
            Some(carried) => {
                Detection::resumed(process, carried, clock::both(), screen.title_writes())
            }
            None => Detection::new(process, clock::machine_now()),
        };
        detection.restore_osc_framing(watching.osc_framing);
        let resume_token = watching.program_resume.token.clone();
        screen.set_progress(detection.progress());
        if detection.title_inherited() {
            screen.inherit_title();
        }
        // Every way this can fail leaves a started process nobody will wait for, so each one
        // ends and reaps it before saying so. An adopted one is still its own daemon's.
        let failed = |error: io::Error| {
            if let Some(pid) = process.filter(|_| child) {
                pty::abandon(pid);
            }
            error
        };
        let hold = Hold::new(watching.held).map_err(failed)?;
        nonblocking(&master).map_err(failed)?;
        let (wake_read, wake) = pipe().map_err(failed)?;
        let writer_wake = writer::duplicate(&wake_read).map_err(failed)?;
        let master = Arc::new(master);
        let mut encoding = Encoding::new(screen.terminal(), grid)
            .map_err(|error| failed(io::Error::other(error.to_string())))?;
        encoding.set_scroll_multiplier(screen.scroll_multiplier());
        let encoding = Arc::new(Mutex::new(encoding));
        let (input, queued) = writer::queue();
        let discards = Arc::new(Discards::default());
        if record.unread_input.is_some() {
            discards.went_stuck();
        }
        let scrollback_saved = watching
            .scrollback_is_saved
            .then(|| (screen.content_seq(), watching.scrollback.store().switched()));
        let io = Arc::new(PaneIo {
            serial,
            master: Arc::clone(&master),
            screen: Mutex::new(screen),
            grid: AtomicU64::new(grid.to_bits()),
            resized: AtomicU64::new(0),
            encoding: Arc::clone(&encoding),
            input: Mutex::new(InputQueue { sender: input, held_for_handoff: false }),
            first_prompt_held: AtomicBool::new(false),
            discards: Arc::clone(&discards),
            closed: AtomicBool::new(false),
            reset_detection: AtomicBool::new(false),
            flow: Flow::default(),
            persister: Some(Arc::clone(watching.persister)),
            scrollback: Some(Arc::clone(watching.scrollback)),
            scrollback_saved: Mutex::new(scrollback_saved),
            hold,
            deferred: Mutex::new(Deferred::default()),
            carried: Mutex::new(None),
            program_resume: Mutex::new(watching.program_resume),
            pending_resume: Mutex::new(watching.pending_resume),
            osc_framing: Mutex::default(),
            self_report: Mutex::new(None),
            answered: AtomicBool::new(false),
            compaction_taken: Mutex::new(None),
            context_changed: AtomicBool::new(false),
            agent_group: AtomicU32::new(0),
            agent_pid: AtomicU32::new(0),
            handed_prompt: OnceLock::new(),
            agent_pid_last: AtomicU32::new(0),
            agent_group_last: AtomicU32::new(0),
            typed: Mutex::default(),
            written_input: Mutex::new(unread::Writes::new(record.unread_input.is_some())),
            begun: Begun::new(process, record.rest.is_some()),
            directories_said: AtomicU64::new(0),
            last_input_at_ms: AtomicU64::new(record.last_input_at_ms.unwrap_or(0)),
            reading: Round::default(),
            unwritten: Unwritten::default(),
        });
        let pane = record.pane.clone();

        let writing = Arc::clone(&master);
        let writer = Writer::new(
            pane.clone(),
            serial,
            encoding,
            Arc::downgrade(&io),
            discards,
            watching.reports.clone(),
            io.unwritten.clone(),
        );
        let entry = io.unwritten.start();
        std::thread::Builder::new()
            .name(format!("write {pane}"))
            .spawn(move || {
                entry.here();
                crate::priority::interactive();
                writer.write(&queued, &writing, &writer_wake);
            })
            .map_err(failed)?;

        let reader = Reader {
            pane: pane.clone(),
            io: Arc::clone(&io),
            wake: wake_read,
            ended: (!child).then(|| Arc::clone(watching.ended)),
            reports: watching.reports.clone(),
            process,
            heard: Heard {
                host: watching.host.to_string(),
                directory: PathBuf::from(&record.directory),
                reports_directory: false,
                unsent: None,
            },
            published: first_published(watching.detection),
            image_paste_published: None,
            shell_foreground: None,
            compaction_unacknowledged: false,
            compression: scrollback_compression::Schedule::default(),
            saving: {
                let mut saving = scrollback_save::Schedule::default();
                if !watching.scrollback_is_saved {
                    saving.wrote(clock::machine_now());
                }
                saving
            },
            detection,
            detecting: Arc::clone(watching.detecting),
            resume_policy: watching.resume_policy.clone(),
            resume_token,
            unsent: None,
            program_status_published: 0,
            unread: if record.unread_input.is_some() {
                Unread::stopped(unread::STUCK_AFTER, io.foreground_group(), clock::now())
            } else {
                Unread::new(unread::STUCK_AFTER)
            },
            unread_unsent: None,
        };
        let entry = io.reading.start();
        std::thread::Builder::new()
            .name(format!("read {pane}"))
            .spawn(move || {
                entry.here();
                crate::priority::interactive();
                reader.run();
            })
            .map_err(failed)?;

        let reaping = process
            .filter(|_| child)
            .map(|pid| reap(pid, pane, serial, Arc::clone(watching.ended)))
            .transpose()
            .map_err(failed)?;

        // A pane handed over comes with its record, and starts with no compaction or close queued as
        // every pane does, so the record says so.
        record.pending.clear();
        record.closes_after_turn = false;
        let helper_launch = if child && record.command.is_some() && record.parent.is_some() {
            HelperLaunch::Starting
        } else {
            HelperLaunch::Untracked
        };
        Ok(Pane {
            record,
            serial,
            episodes: crate::episodes::Episodes::default(),
            quiet_before_orphaned: None,
            kept_after_parent_closed: false,
            hidden_from: None,
            body: PaneBody::Terminal(Box::new(TerminalPane {
                io,
                wake,
                process,
                reaping,
                last_save: None,
                turns: watching.turns,
                seen_statuses: Vec::new(),
                wait_declared_at: None,
                helper_launch,
                session_name: SessionName::default(),
                compaction: Compaction::default(),
                compaction_start_generation: None,
                ready: crate::ready_line::Ready::default(),
                close_after_turn: None,
                session_id: None,
                session_group: None,
                confirms_prompts: false,
                context_session: None,
                heard_from: HashSet::new(),
                resume: None,
                resume_left: None,
                crash_resume: None,
                left_unsaid: None,
                unnamed_agent: None,
                crash_report: None,
                resume_missed: None,
                helper_group: None,
                gave_way: None,
                block: None,
                blocked_since_ms: None,
                answering: false,
                restart_env: crate::persist::Environment::default(),
            })),
        })
    }

    pub(crate) fn live_cwd(&self) -> Option<PathBuf> {
        let terminal = self.body.terminal()?;
        live_cwd(terminal.io.master.as_fd(), terminal.process)
    }

    pub(crate) fn hang_up(self, reason: proto::DetachReason) {
        if let PaneBody::Terminal(terminal) = self.body {
            terminal.hang_up(&self.record.pane, reason);
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CloseAfterTurn {
    pub(crate) session: Option<String>,
    pub(crate) by: String,
    pub(crate) linked_author: Option<String>,
}

/// A resume whose agent left its pane, and when the state file stops holding it.
#[derive(Debug)]
pub(crate) struct ResumeLeft {
    pub(crate) resume: crate::persist::Resume,
    pub(crate) until: Moment,
    /// A restart ended the agent and typed this resume at its shell, so the pane's record still
    /// shows the session, and the agent that starts takes the resume back as its own.
    pub(crate) restarted: bool,
}

/// An agent that has left its pane before its shell said how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftUnsaid {
    pub(crate) harness: String,
    pub(crate) at_ms: u64,
    /// It left its work, which is a finish nobody has seen unless it crashed. Held back until
    /// that is known, so that a crash is not told as a finish first.
    pub(crate) finished: bool,
}

impl TerminalPane {
    pub(crate) fn has_shell_in_foreground(&self) -> bool {
        self.process.is_some() && self.io.foreground_group() == self.process
    }
    pub(crate) fn process(&self) -> Option<i32> {
        self.process
    }

    /// The process groups a hang-up signals: its shell's, and whatever holds its terminal's
    /// foreground.
    pub(crate) fn groups(&self) -> Vec<i32> {
        let foreground = self.io.foreground_group().filter(|group| Some(*group) != self.process);
        self.process.into_iter().chain(foreground).collect()
    }

    /// Takes the panes the agent has already been given a message from this turn
    /// (`heard_from`) out of a wait on their messages: their answers came before the wait did.
    /// A wait left on nobody is reported as no wait, since there is nothing to wait for.
    pub(crate) fn drop_answered_wait(
        &self,
        pane: &str,
        report: &mut proto::pane_request::Report,
        launch_failed: impl Fn(&str) -> bool,
    ) {
        let senders = &mut report.waiting_until_messages_from;
        if senders.is_empty() {
            return;
        }
        senders.retain(|sender| {
            let answered = self.heard_from.contains(sender.as_str());
            if answered {
                log::info("daemon.wait.answered", fields! { "pane" => pane, "sender" => sender });
            }
            !answered && !launch_failed(sender)
        });
        if senders.is_empty() {
            report.waiting = Some(String::new());
            report.waiting_deadline_after_ms = None;
        }
    }

    /// Whether the agent holds a wait it declared, rather than one its screen shows.
    pub(crate) fn holds_declared_wait(&self, record: &proto::Pane) -> bool {
        let waiting = record.facts.as_ref().is_some_and(|facts| facts.waiting.is_some());
        waiting && !self.turns.wait_on_screen
    }

    /// Puts the agent's session and how it resumes on the record, as `session_id` and `resume`
    /// stand; true when that changed the record, which the caller then publishes. The session is
    /// the resume's when a wake has forgotten the id, since the agent still runs that session,
    /// when a restart has ended the agent to resume it ([`ResumeLeft::restarted`]), and when the
    /// agent crashed, since a restart can still resume it.
    pub(crate) fn describe_session(&self, record: &mut proto::Pane) -> bool {
        let restarted = self.resume_left.as_ref().filter(|left| left.restarted);
        let resume = self
            .resume
            .as_ref()
            .or(restarted.map(|left| &left.resume))
            .or(self.crash_resume.as_ref());
        let session_id =
            self.session_id.clone().or_else(|| resume.map(|resume| resume.session.clone()));
        let resume = resume.map(crate::persist::Resume::record);
        let changed = record.session != session_id || record.resume != resume;
        record.session = session_id;
        record.resume = resume;
        changed
    }

    /// Ends the pane: its bridge told why, SIGHUP to its shell's process group and to whatever
    /// holds its terminal's foreground, SIGKILL to either still there after [`KILL_GRACE`], and
    /// its master closed once its reader, its writer and the connections that looked it up let
    /// go of it. Its bridge's connection lets go at once (`Bridge::detach`); an input connection
    /// holds it only weakly.
    ///
    /// An adopted pane's process is reaped by whoever adopted it, so once it has ended its pid is
    /// free for any process: its groups are signaled only while that pid is not somebody else's.
    fn hang_up(self, pane: &str, reason: proto::DetachReason) {
        if let Some(last_save) = self.last_save
            && let Some((saved, _)) = self.io.read_scrollback(pane)
        {
            last_save.fill(saved);
        }
        let held = self.reaping.as_ref().and_then(Reaping::hold);
        self.io.close(reason);
        let foreground = self.io.foreground_group().filter(|group| Some(*group) != self.process);
        let theirs = held.is_none()
            && self.process.is_some_and(|pid| {
                !adopted_group_is_ours(
                    pty::session_of(self.io.master()) == Some(pid),
                    pty::process_exists(pid),
                )
            });
        let groups: Vec<i32> = if theirs {
            log::info(
                "daemon.pane.not_signaled",
                fields! {
                    "pane" => pane,
                    "shell_pid" => self.process.unwrap_or_default(),
                    "why" => "its shell has ended and its pid now belongs to another process",
                },
            );
            Vec::new()
        } else {
            self.process.into_iter().chain(foreground).collect()
        };
        for &group in &groups {
            if (held.is_some() && Some(group) == self.process)
                || self.process.is_none_or(|session| group_in_session(group, session))
            {
                pty::hang_up(group);
            }
        }
        kill_after_grace(groups, self.process, held, pane);
        drop(self.wake);
    }
}

/// Whether an adopted pane's process group, named by its shell's pid, can only be the pane's.
/// While the shell lives it leads the session the pane's terminal belongs to. Once it has ended,
/// its group keeps the id while any process of the pane is still in it, and the kernel reuses no
/// id still in use, so a process that has the pid while not leading the pane's session is a
/// stranger's.
fn adopted_group_is_ours(leads_the_terminal: bool, pid_in_use: bool) -> bool {
    leads_the_terminal || !pid_in_use
}

fn live_cwd(master: BorrowedFd<'_>, process: Option<i32>) -> Option<PathBuf> {
    pty::foreground_group(master).and_then(process::cwd).or_else(|| process.and_then(process::cwd))
}

/// What the reader has heard about where the pane's program is.
#[derive(Debug)]
struct Heard {
    host: String,
    /// The last directory published.
    directory: PathBuf,
    /// Whether the program reports its directory itself (OSC 7), after which the reader stops
    /// asking the kernel.
    reports_directory: bool,
    /// A directory the queue dropped, to send again at the next check.
    unsent: Option<PathBuf>,
}

impl Heard {
    /// Publishes a directory unless it is the last one published. One the queue dropped is kept
    /// for the next check to send again, which the reader schedules ([`retry_due`]).
    fn moved_to(&mut self, directory: PathBuf, serial: u64, reports: &Reports) {
        self.unsent = None;
        if directory == self.directory {
            return;
        }
        if reports.send(serial, Reported::Cwd(directory.clone())) {
            self.directory = directory;
        } else {
            self.unsent = Some(directory);
        }
    }
}

/// A wait as `poll` takes it, in whole milliseconds, rounded up: rounded down, a deadline less
/// than a millisecond away becomes a wait of zero, and the reader spins until it arrives.
fn poll_timeout_ms(left: Duration) -> i32 {
    i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
}

/// When the reader next checks the directory: as scheduled, or a cadence from now when a
/// directory the queue dropped is waiting. Not only after output, which is when the check is
/// otherwise scheduled: a pane that has gone quiet would never send it, and a restart would
/// bring the pane back in the directory before.
fn retry_due(due: Option<Instant>, heard: &Heard, now: Instant) -> Option<Instant> {
    due.or_else(|| heard.unsent.is_some().then(|| now + CWD_CADENCE))
}

/// The agent state a pane's reader starts from: what the daemon it was taken over from last
/// published, which a resumed detector does not publish again. So an agent taken over idle has its
/// next turn marked, and one taken over mid-turn does not have the rest of that turn taken for
/// the whole of it.
fn first_published(carried: Option<&proto::handoff::Detection>) -> proto::AgentState {
    carried
        .filter(|carried| carried.emitted)
        .map_or(proto::AgentState::Unknown, proto::handoff::Detection::emitted_state)
}

struct Reader {
    /// The pane's name, for what its reader logs.
    pane: String,
    io: Arc<PaneIo>,
    wake: OwnedFd,
    /// Told when the PTY closes, for a pane with no child to wait for.
    ended: Option<Ended>,
    reports: Reports,
    process: Option<i32>,
    heard: Heard,
    detection: Detection,
    detecting: Arc<Detecting>,
    resume_policy: program_resume::Policy,
    resume_token: Option<program_resume::Token>,
    /// What detection published that the queue dropped, to send again at the next tick.
    unsent: Option<Reported>,
    program_status_published: u64,
    /// The agent state detection last published.
    published: proto::AgentState,
    image_paste_published: Option<bool>,
    shell_foreground: Option<bool>,
    /// Whether the pane's program has stopped reading its input.
    unread: Unread,
    /// What [`Reader::look_at_input`] published that the queue dropped, to send again.
    unread_unsent: Option<Reported>,
    /// A compaction taken that detection has been told of, to say so to the session once the
    /// state it leads to has been sent.
    compaction_unacknowledged: bool,
    compression: scrollback_compression::Schedule,
    saving: scrollback_save::Schedule,
}

impl Reader {
    /// Tells the session that detection has read the compaction its agent took, once the state
    /// that led to has reached the session: reports arrive in order, so it lands after them.
    fn acknowledge_compaction(&mut self) {
        if self.compaction_unacknowledged
            && self.unsent.is_none()
            && self.reports.send(self.io.serial, Reported::CompactionHeard)
        {
            self.compaction_unacknowledged = false;
        }
    }

    /// Hands detection what the session learned about the pane since the last round: a report
    /// its agent made, an answer typed at it, a compaction it took and a change of context.
    fn hear_from_the_session(&mut self) {
        if let Some((agent, state)) = self.io.take_self_report() {
            self.detection.report(&agent, state, clock::both());
        }
        if self.io.take_answered() {
            self.detection.answered(clock::both());
        }
        let compaction_taken =
            poison::lock(&self.io.compaction_taken, "daemon.pane.compaction_taken").take();
        if let Some(typed) = compaction_taken {
            self.detection.compacting(typed, clock::both());
            self.compaction_unacknowledged = true;
        }
        if self.io.context_changed.swap(false, Ordering::AcqRel) {
            self.detection.context_changed();
        }
    }

    /// Reads the pane's output until its PTY closes or the pane lets go.
    ///
    /// Each chunk goes to the pane's terminal under the pane's lock; what it asked for is sent
    /// on once the lock is released. Nothing on this path waits for the session lock.
    fn run(mut self) {
        let io = Arc::clone(&self.io);
        let _leaving = Leaving(&io.hold);
        let mut buffer = vec![0u8; 64 * 1024];
        // When the directory is next worth checking. The poll's timeout is the cadence, so
        // neither this check nor agent detection needs a thread of its own.
        let mut due: Option<Instant> = None;
        let mut looking = false;
        loop {
            // Here, with every byte read so far in the terminal, is where a handoff stops it.
            // What detection knows goes with the pane if it is being handed over, a report the
            // agent made just before included.
            let (io, detection) = (&self.io, &mut self.detection);
            io.hold.park(
                || io.is_closed(),
                || {
                    if let Some((agent, state)) = io.take_self_report() {
                        detection.report(&agent, state, clock::both());
                    }
                    io.carry(detection.carried(clock::now()));
                    *poison::lock(&io.osc_framing, "daemon.pane.osc_framing") =
                        detection.osc_framing();
                },
            );
            self.hear_from_the_session();
            let begun = self.begin_round(&mut looking);
            let master = self.io.master.as_raw_fd();
            let mut watched = [
                libc::pollfd { fd: master, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.io.hold.polled(), events: libc::POLLIN, revents: 0 },
            ];
            due = retry_due(due, &self.heard, clock::machine_now());
            let next = [due, self.compression.due(), self.saving.due()]
                .into_iter()
                .flatten()
                .fold(self.detection.due(), Instant::min);
            let left = next.saturating_duration_since(clock::machine_now());
            if !left.is_zero() && self.unsent.is_none() && self.unread_unsent.is_none() {
                self.io.reading.end(begun);
            }
            let timeout = poll_timeout_ms(left);
            // SAFETY: `watched` is a valid array of three pollfds for the length given.
            let ready = unsafe { libc::poll(watched.as_mut_ptr(), 3, timeout) };
            if ready == -1 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if watched[1].revents != 0 {
                return;
            }
            if watched[2].revents != 0 {
                continue;
            }
            let now = clock::both();
            if due.is_some_and(|due| now.machine >= due) {
                due = None;
                self.check_directory();
            }
            if now.machine >= self.detection.due() {
                let starting = self.detection.in_startup_grace();
                self.tick(now, watched[0].revents == 0);
                // The look the startup grace ends on judges nothing.
                looking &= starting && !self.detection.in_startup_grace();
                if looking {
                    self.detection.look_now();
                }
                self.acknowledge_compaction();
            }
            // Ridden on detection's ticks, which come at least twice a second.
            self.look_at_input(now);
            if watched[0].revents == 0 {
                // Read afresh: the gap between steps is a millisecond, and the round's work
                // above can take longer than that.
                let now = clock::machine_now();
                self.compress_scrollback(now);
                self.save_scrollback(now);
                continue;
            }
            // SAFETY: `buffer` is valid for writes of its length.
            let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                let chunk = &buffer[..read.cast_unsigned()];
                self.io.begun.drew(clock::both());
                self.io.wait_for_room(stream::GRACE);
                let progress = self.observe_reports(chunk);
                let happened = self.io.output(chunk, self.process, progress.as_deref());
                self.io.dispatch(happened, &mut self.heard, &self.reports);
                self.publish_settled_status();
                let now = clock::machine_now();
                if !self.heard.reports_directory && due.is_none() {
                    due = Some(now + CWD_CADENCE);
                }
                self.saving.wrote(now);
                self.save_scrollback(now);
                continue;
            }
            if read == -1
                && matches!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                )
            {
                continue;
            }
            // End of file, or EIO: every process holding the terminal has closed it.
            if let Some(ended) = &self.ended {
                ended(self.io.serial, None);
            }
            return;
        }
    }

    /// Compresses a step of the pane's history if it has been quiet long enough. Only on a round
    /// that found no output to read, so a pane that keeps writing is never made to wait.
    fn compress_scrollback(&mut self, now: Instant) {
        let pass = self.compression.visit(&mut self.io.screen(), now);
        if let Some(pass) = pass {
            log::debug(
                "daemon.pane.scrollback_compressed",
                fields! {
                    "pane" => &self.pane,
                    "pages" => pass.after.pages,
                    "compressed_pages" => pass.after.compressed_pages,
                    "resident_bytes_before" => pass.before.resident_bytes,
                    "resident_bytes_after" => pass.after.resident_bytes,
                },
            );
        }
    }

    /// Saves the pane's scrollback if its schedule says it is time.
    fn save_scrollback(&mut self, now: Instant) {
        let Some(store) = self.io.scrollback.as_deref().map(Saver::store) else { return };
        if !self.saving.visit(store.on(), store.switched(), now) {
            return;
        }
        let read = self.io.save_scrollback(&self.pane);
        self.saving.saved(clock::machine_now(), read);
    }

    /// Detects the pane's agent, and looks at what else of its programs may have changed.
    fn tick(&mut self, now: clock::Both, drained: bool) {
        let foreground = self.io.foreground_group();
        self.detect(now, foreground);
        let at_shell = self.process.is_some() && foreground == self.process;
        if self.shell_foreground != Some(at_shell)
            && self.reports.send(self.io.serial, Reported::ShellForegroundChanged)
        {
            self.shell_foreground = Some(at_shell);
        }
        self.publish_program_status(foreground, drained);
        self.publish_settled_status();
        if self.resume_token.is_some() {
            self.check_resume_owner();
        }
    }

    /// Hands `chunk` to detection and acts on the resume reports and run marker in it. Returns
    /// the OSC 9 payload when one arrived.
    fn observe_reports(&mut self, chunk: &[u8]) -> Option<String> {
        let mut resume_reports = Vec::new();
        let mut run_started = false;
        let mut run_ended = None;
        let progress = self
            .detection
            .observe(chunk, |private| match private {
                zeno_detect::Private::Resume(body) => {
                    if self.resume_token.is_some() {
                        resume_reports.push(body.to_vec());
                    }
                }
                zeno_detect::Private::RunStarted => run_started = true,
                zeno_detect::Private::RunEnded(status) => run_ended = Some(status),
            })
            .map(str::to_string);
        if run_started {
            self.io.screen().program_status.command(Command::run_started);
        }
        if let Some(status) = run_ended {
            let now_ms = clock::now_ms();
            self.io.screen().program_status.command(|command| command.run_ended(status, now_ms));
            self.reports.send(self.io.serial, Reported::RunEnded(status));
        }
        if !resume_reports.is_empty() {
            self.io.check_resume_launch();
        }
        for body in &resume_reports {
            self.program_resume(body);
        }
        progress
    }

    fn check_resume_owner(&self) {
        self.io.check_resume_launch();
        let changed = poison::lock(&self.io.program_resume, "daemon.pane.program_resume")
            .check_owner(clock::now_ms());
        if changed && let Some(persister) = &self.io.persister {
            persister.changed();
        }
    }

    fn program_resume(&self, body: &[u8]) {
        let Some(token) = &self.resume_token else { return };
        let now_seconds = program_resume::now_seconds();
        let Some(report) =
            program_resume::Report::read(body, token).filter(|report| report.fresh(now_seconds))
        else {
            return;
        };
        let Some(uid) = program_resume::uid() else { return };
        let Some(session) = pty::session_of(self.io.master.as_fd()) else { return };
        let Some(owner) = program_resume::Owner::of(report.pid, session, uid) else { return };
        let existing = {
            let mut held = poison::lock(&self.io.program_resume, "daemon.pane.program_resume");
            if !held.permit(owner, &report, now_seconds) {
                return;
            }
            held.owner()
        };
        if existing.is_some_and(|existing| owner.descends_from(existing)) {
            return;
        }
        if self.foreground_harness_resumes(session) {
            self.io.harness_resume(true);
            return;
        }
        if self.detecting.manifests().is_some() {
            self.io.harness_resume(false);
        }
        let record = report.record(token, &self.resume_policy.home, uid).filter(|record| {
            let permitted = self.resume_policy.permits(record);
            if !permitted {
                log::debug("daemon.program_resume.denied", fields! { "pane" => &self.pane });
            }
            permitted
        });
        let changed = poison::lock(&self.io.program_resume, "daemon.pane.program_resume")
            .register(owner, record);
        if changed && let Some(persister) = &self.io.persister {
            persister.changed();
        }
    }

    fn foreground_harness_resumes(&self, session: i32) -> bool {
        use zeno_detect::Processes as _;
        let Some(manifests) = self.detecting.manifests() else { return false };
        let Some(group) = self.io.foreground_group().and_then(|pid| u32::try_from(pid).ok()) else {
            return false;
        };
        let Some(job) = zeno_detect::System.job(session.cast_unsigned(), group) else {
            return false;
        };
        zeno_detect::agent_process(&job, &manifests)
            .is_some_and(|(agent, _)| manifests.has_session_resume(&agent))
    }

    fn publish_program_status(&mut self, foreground: Option<i32>, drained: bool) {
        let looks = {
            let screen = self.io.screen();
            screen.program_status.command_wants_foreground()
                && screen.terminal().active_screen() == zeno_vt::Screen::Primary
        };
        // A command's end waits for its last output, as its finish is read after it.
        let seen = looks
            .then(|| self.foreground_command(foreground))
            .flatten()
            .filter(|seen| matches!(seen, Foreground::Command(_)) || drained);
        let agent = self.io.agent_group().is_some();
        // What is left of an agent that has gone, such as its own servers, until its shell takes
        // the terminal back.
        let leftover = foreground != self.process
            && foreground.map(i32::cast_unsigned)
                == Some(self.io.agent_group_last.load(Ordering::Acquire));
        let agent_in_front = agent && foreground.map(i32::cast_unsigned) == self.io.agent_group();
        // The shell may have said how its agent ended, in output not read yet, before it ran this.
        let another = matches!(seen, Some(Foreground::Command(_)))
            && !leftover
            && !pty::has_output(self.io.master.as_fd());
        let typed_ms = self.io.last_input_at_ms();
        let now_ms = clock::now_ms();
        let mut screen = self.io.screen();
        let status = &mut screen.program_status;
        status.has_agent = self.detection.has_agent();
        status.observe_foreground(self.process, foreground, drained);
        if let Some(typed_ms) = typed_ms {
            status.typed(typed_ms);
        }
        status.command(|command| {
            if agent {
                command.hide();
            }
            if agent_in_front {
                command.runs_agent();
            }
            if another {
                command.another_runs();
            }
            if let Some(seen) = &seen {
                command.foreground(seen, now_ms);
            }
        });
        let generation = status.generation();
        if generation == self.program_status_published {
            return;
        }
        let records = status.records();
        drop(screen);
        if self.reports.send(self.io.serial, Reported::ProgramStatus(records)) {
            self.program_status_published = generation;
        }
    }

    fn publish_settled_status(&self) {
        let now_ms = clock::now_ms();
        let owed = self.io.screen().program_status.owed_status(now_ms);
        if let crate::command_status::Owed::Settled(exit) = owed
            && self.reports.send(self.io.serial, Reported::AgentEnded(exit))
        {
            self.io
                .screen()
                .program_status
                .command(|command| command.forget_settled_status(now_ms));
        }
    }

    /// What runs in the terminal's foreground, or `None` when that cannot be read. A shell without job control - the one running a pane's `--run` command - keeps
    /// its commands in its own process group, so the group's other members count too. A copy of
    /// the shell in that group is the shell at work, as a login profile's `$(...)` is, and not a
    /// command; one in a group of its own is a shell somebody ran.
    fn foreground_command(&self, foreground: Option<i32>) -> Option<Foreground> {
        use zeno_detect::Processes as _;
        let shell = u32::try_from(self.process?).ok()?;
        let group = u32::try_from(foreground?).ok()?;
        let job = zeno_detect::System.job(shell, group)?;
        let mut others: Vec<_> =
            job.processes.into_iter().filter(|process| process.pid != shell).collect();
        if group == shell && !others.is_empty() {
            let shell = zeno_detect::System.leader(shell)?.processes.into_iter().next()?;
            others.retain(|process| process.name != shell.name);
        }
        let named = others.iter().find(|process| process.pid == group).or(others.first());
        Some(named.map_or(Foreground::Shell, |process| {
            Foreground::Command(crate::command_status::Process {
                pid: process.pid,
                program: process.name.clone(),
                name: process.argv0.clone().unwrap_or_else(|| process.name.clone()),
            })
        }))
    }

    /// Ticks the pane's agent detection, and publishes what it says changed.
    fn detect(&mut self, now: clock::Both, foreground: Option<i32>) {
        let published = self
            .detection
            .tick(&self.pane, &self.io, &self.detecting, now, foreground)
            .map(|publication| {
                let (agent, state) = detect::recorded(&publication);
                let again = state == proto::AgentState::Blocked
                    && self.detection.published_after_ignored_key();
                let (reported, unreadable) = (publication.reported, publication.unreadable);
                let answering = publication.answering;
                Reported::Agent {
                    agent,
                    state,
                    source: detect::state_source(publication.source),
                    reported,
                    unreadable,
                    waiting: publication.waiting,
                    screen_wait_ran_out: self.detection.screen_wait_ran_out(),
                    prompt_covered_by: publication.prompt_covered_by,
                    again,
                    answering,
                }
            });
        if let Some(Reported::Agent { state, .. }) = &published {
            // A turn a chore started - a rename, say - is not the agent's answer to anything,
            // and the mark of the turn before it is kept.
            if Turn::between(self.published, *state) == Turn::Started
                && self.io.turn_started(clock::now()) != Some(TypedBy::Chore)
            {
                self.io.screen().mark_turn();
            }
            self.published = *state;
        }
        publish_agent(&self.reports, self.io.serial, published, &mut self.unsent);
        let image_paste = self.detection.image_paste_ready();
        if Some(image_paste) != self.image_paste_published
            && self.reports.send(self.io.serial, Reported::ImagePaste(image_paste))
        {
            self.image_paste_published = Some(image_paste);
        }
    }

    /// Begins a round of the loop, with the looks that a test moving the clock waits for: it can
    /// move it past what a look times before that look would next come.
    fn begin_round(&mut self, looking: &mut bool) -> u64 {
        let begun = self.io.reading.begin();
        if self.io.reading.take_look() {
            *looking = true;
            self.detection.look_now();
        }
        if self.io.reading.is_wanted() {
            self.unread.look_now();
            self.look_at_input(clock::both());
        }
        begun
    }

    /// Looks at what the pane's program has left unread, when that is worth a look, and
    /// publishes it having stopped reading or read again.
    fn look_at_input(&mut self, now: clock::Both) {
        // A restart empties the terminal's input, which is not the program reading.
        if self.io.discards.is_restarting() {
            return;
        }
        let seen_reading = self.unread.seen_reading();
        let change = {
            let mut written = self.io.written_input();
            let input_at = written.typed_at;
            if self.unread.due(input_at, now) {
                let look = unread::Look {
                    group: self.io.foreground_group(),
                    queued: pty::queued(self.io.master.as_fd())
                        .ok()
                        .map(|queue| written.queued(queue)),
                    lines: written.lines,
                };
                self.unread.looked(look, input_at, now).map(|change| (change, look.group))
            } else {
                None
            }
        };
        if let Some(group) = self.unread.seen_reading()
            && seen_reading != Some(group)
        {
            log::debug(
                "daemon.pane.seen_reading",
                fields! { "pane" => self.pane, "group" => group },
            );
        }
        let published = change.map(|(change, group)| {
            let dropped = match change {
                unread::Change::Stopped { .. } => {
                    self.io.discards.went_stuck();
                    0
                }
                unread::Change::Cleared { .. } => self.io.discards.reading_again(),
            };
            let stopped = match change {
                unread::Change::Stopped { .. } => {
                    group.and_then(|group| self.stopped_program(group))
                }
                unread::Change::Cleared { .. } => None,
            };
            Reported::UnreadInput(said_unread(&self.pane, change, stopped, dropped, now.daemon))
        });
        publish_agent(&self.reports, self.io.serial, published, &mut self.unread_unsent);
    }

    /// Detection can retain an agent across a probe that misses it. Check the job again so an
    /// agent that has exited under a wrapper does not get blamed for the wrapper's unread input.
    fn stopped_program(&self, group: i32) -> Option<(String, i32)> {
        let agent = || {
            let shell = self.process.and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
            let manifests = self.detecting.manifests()?;
            let group = u32::try_from(group).ok()?;
            let found = zeno_detect::probe(shell, Some(group), &zeno_detect::System, &manifests);
            Some((found.agent?.id().to_string(), i32::try_from(found.pid?).ok()?))
        };
        agent().or_else(|| leader(group))
    }

    /// Publishes the directory the pane's program is in: the kernel's word for a shell that
    /// does not say, or again what a shell that does said last, if the queue dropped it.
    fn check_directory(&mut self) {
        let latest = if self.heard.reports_directory {
            self.heard.unsent.take()
        } else {
            live_cwd(self.io.master.as_fd(), self.process)
        };
        if let Some(directory) = latest {
            self.heard.moved_to(directory, self.io.serial, &self.reports);
        }
    }
}

/// What the pane's record says of a change in its program's reading, logged as it is said.
fn said_unread(
    pane: &str,
    change: unread::Change,
    stopped: Option<(String, i32)>,
    pointer_dropped: u64,
    now: Moment,
) -> Option<proto::UnreadInput> {
    match change {
        unread::Change::Stopped { bytes, since } => {
            let (program, pid) = stopped.unwrap_or_default();
            let waited = now.saturating_duration_since(since);
            log::warn(
                "daemon.pane.unread_input",
                fields! {
                    "pane" => pane,
                    "bytes" => bytes,
                    "program" => program,
                    "program_pid" => pid,
                    "unread_ms" => waited.as_millis(),
                    "impact" => "the pane's program is not reading what is typed or sent to it, \
                                 so it paints nothing in answer; its agent reads as stuck, and \
                                 messages for it wait until it reads",
                    "check" => "whether the program is hung or waiting on something of its own: \
                                interrupting it, or ending it and resuming its session, are the \
                                ways out",
                },
            );
            let waited_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
            let since_ms = clock::now_ms().saturating_sub(waited_ms);
            Some(proto::UnreadInput { bytes, since_ms, program, pid, number: 0 })
        }
        unread::Change::Cleared { stopped_for, why } => {
            log::info(
                "daemon.pane.reading_again",
                fields! {
                    "pane" => pane,
                    "stopped_ms" => stopped_for.as_millis(),
                    "why" => why.as_str(),
                    "pointer_dropped" => pointer_dropped,
                },
            );
            None
        }
    }
}

/// The program leading a process group, as its own `argv[0]` names it, else as the kernel does,
/// and its pid.
fn leader(group: i32) -> Option<(String, i32)> {
    use zeno_detect::Processes;
    let job = zeno_detect::System.leader(u32::try_from(group).ok()?)?;
    let leader = job.processes.into_iter().find(|process| process.pid == job.group)?;
    Some((leader.argv0.unwrap_or(leader.name), i32::try_from(leader.pid).ok()?))
}

/// Sends what detection just published, or else what the queue last dropped. The detector counts
/// a publication as made once it has made it, so a dropped one would otherwise stand until the
/// agent's state next changed.
fn publish_agent(
    reports: &Reports,
    serial: u64,
    published: Option<Reported>,
    unsent: &mut Option<Reported>,
) {
    let Some(agent) = published.or_else(|| unsent.take()) else { return };
    *unsent = (!reports.send(serial, agent.clone())).then_some(agent);
}

/// Waits for a pane's process to end, and says how it ended as a shell reports it in `$?`: its
/// exit code, or 128 plus the signal that ended it.
fn wait(pid: i32, pane: &str, reaping: &Reaping) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    let status = wait_status(pid, reaping);
    match status {
        Ok(status) => status.code().or_else(|| status.signal().map(|signal| 128 + signal)),
        Err(error) => {
            log::error(
                "daemon.pane.wait_failed",
                fields! {
                    "pane" => pane,
                    "error" => error,
                    "impact" => "the pane is closed without an exit status, and its process may \
                                 be left unreaped",
                },
            );
            None
        }
    }
}

fn wait_status(pid: i32, reaping: &Reaping) -> io::Result<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    let mut exited = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
    // SAFETY: waitid observes this daemon's child without reaping it. The siginfo buffer is writable.
    let observed = retry_wait(|| unsafe {
        libc::waitid(
            libc::P_PID,
            pid.cast_unsigned(),
            exited.as_mut_ptr(),
            libc::WEXITED | libc::WNOWAIT,
        )
    });
    let state = poison::lock(&reaping.state, "daemon.pane.reaping");
    let mut state = reaping
        .released
        .wait_while(state, |state| matches!(state, ReapState::Held))
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut status = 0;
    // SAFETY: waitid observed this child exit, and only this waiter reaps it.
    let result =
        observed.and_then(|()| retry_wait(|| unsafe { libc::waitpid(pid, &raw mut status, 0) }));
    *state = ReapState::Reaped;
    result.map(|()| std::process::ExitStatus::from_raw(status))
}

fn retry_wait(mut wait: impl FnMut() -> i32) -> io::Result<()> {
    loop {
        if wait() >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// The master is shared by a reader that polls before reading and a writer that must never
/// block past the pane's end, so neither wants a blocking descriptor.
fn nonblocking(master: &OwnedFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor this process owns.
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A pipe whose two ends are close-on-exec. A pane forked in the moment before they are marked
/// still gets neither (`descriptors.rs`).
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [-1; 2];
    // SAFETY: `ends` has room for the two descriptors pipe writes.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe succeeded, so both are open descriptors this function now owns.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    for end in [&read, &write] {
        // SAFETY: fcntl on a descriptor this function owns.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((read, write))
}

#[cfg(test)]
impl PaneIo {
    /// A pane with no program and no threads, for tests of what connections do with one.
    pub(crate) fn idle(serial: u64) -> Arc<PaneIo> {
        use crate::screen::{self, Appearance};
        let master = OwnedFd::from(std::fs::File::open("/dev/null").expect("/dev/null"));
        let settled = Settled {
            generation: 0,
            appearance: Appearance::of(&proto::Settings::default()),
            scrollback: screen::scrollback_bytes(&proto::Settings::default()),
            scroll_multiplier: 1.0,
            commands: crate::command_status::CommandSettings::default(),
        };
        let grid = Grid::FALLBACK;
        let screen = Screen::new(grid, &settled).expect("a terminal");
        let encoding = Encoding::new(screen.terminal(), grid).expect("encoders");
        let (input, _) = writer::queue();
        Arc::new(PaneIo {
            serial,
            master: Arc::new(master),
            screen: Mutex::new(screen),
            grid: AtomicU64::new(grid.to_bits()),
            resized: AtomicU64::new(0),
            encoding: Arc::new(Mutex::new(encoding)),
            input: Mutex::new(InputQueue { sender: input, held_for_handoff: false }),
            first_prompt_held: AtomicBool::new(false),
            discards: Arc::default(),
            closed: AtomicBool::new(false),
            reset_detection: AtomicBool::new(false),
            flow: Flow::default(),
            persister: None,
            scrollback: None,
            scrollback_saved: Mutex::new(None),
            hold: Hold::new(false).expect("a pipe"),
            deferred: Mutex::new(Deferred::default()),
            carried: Mutex::new(None),
            program_resume: Mutex::default(),
            pending_resume: Mutex::default(),
            osc_framing: Mutex::default(),
            self_report: Mutex::new(None),
            answered: AtomicBool::new(false),
            compaction_taken: Mutex::new(None),
            context_changed: AtomicBool::new(false),
            agent_group: AtomicU32::new(0),
            agent_pid: AtomicU32::new(0),
            handed_prompt: OnceLock::new(),
            agent_pid_last: AtomicU32::new(0),
            agent_group_last: AtomicU32::new(0),
            typed: Mutex::default(),
            written_input: Mutex::default(),
            begun: Begun::new(None, false),
            directories_said: AtomicU64::new(0),
            last_input_at_ms: AtomicU64::new(0),
            reading: Round::default(),
            unwritten: Unwritten::default(),
        })
    }

    pub(crate) fn encoding(&self) -> Arc<Mutex<Encoding>> {
        Arc::clone(&self.encoding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kill::testing;

    #[test]
    fn closing_a_pane_ends_a_child_its_first_kill_missed() {
        testing::first_kill_reaches_the_leader_alone();
        let (leader, child) = testing::stubborn();
        let group = leader.id().cast_signed();
        let (ended, receive) = std::sync::mpsc::channel();
        let reaping = reap(
            group,
            "p1".into(),
            1,
            Arc::new(move |_, status| {
                ended.send(status).unwrap();
            }),
        )
        .unwrap();
        let held = reaping.hold().expect("the leader is still ours to reap");
        pty::hang_up(group);
        kill_what_outlasts(Duration::ZERO, vec![group], Some(group), Some(&held), "p1");
        testing::assert_gone(child);
        drop(held);
        assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), Some(137));
    }

    #[test]
    #[expect(clippy::zombie_processes, reason = "the pane waiter reaps this child")]
    fn a_pane_leader_stays_unreaped_while_its_group_can_be_signaled() {
        let leader = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pid = leader.id().cast_signed();
        let (ended, receive) = std::sync::mpsc::channel();
        let reaping = reap(
            pid,
            "p1".into(),
            1,
            Arc::new(move |_, status| {
                ended.send(status).unwrap();
            }),
        )
        .unwrap();
        let held = reaping.hold().expect("the leader is still ours to reap");
        // SAFETY: pid is the child the test started and holds unreaped.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let until = Instant::now() + Duration::from_secs(5);
        while pty::process_started(pid).is_some() {
            assert!(Instant::now() < until, "the child did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pty::process_exists(pid), "the exited child still owns its pid");
        assert!(receive.try_recv().is_err());
        drop(held);
        assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), Some(137));
    }

    #[test]
    fn a_wait_shorter_than_a_millisecond_is_not_a_poll_that_returns_at_once() {
        assert_eq!(poll_timeout_ms(Duration::ZERO), 0);
        assert_eq!(poll_timeout_ms(Duration::from_micros(1)), 1);
        assert_eq!(poll_timeout_ms(Duration::from_micros(900)), 1);
        assert_eq!(poll_timeout_ms(Duration::from_millis(1)), 1);
        assert_eq!(poll_timeout_ms(Duration::from_micros(1_001)), 2);
        assert_eq!(poll_timeout_ms(Duration::MAX), i32::MAX);
    }

    /// A pointer moved over an agent after a ring is echoed like typing but prompts nobody: the
    /// turn the ring starts is still the doorbell's. Somebody's keys make it theirs.
    #[test]
    fn a_pointer_after_a_ring_leaves_the_turn_the_doorbells() {
        let io = PaneIo::idle(1);
        let rung = clock::now();
        io.wrote_input(rung, false, Some(TypedBy::Doorbell));
        io.wrote_input(rung + Duration::from_secs(1), false, None);
        let soon = rung + Duration::from_secs(2);
        assert_eq!(io.typed_just_now(soon), Some(TypedBy::Doorbell));
        assert_eq!(io.typed_just_now(rung + TYPED_TURN), None, "the pointer kept it open");
        io.wrote_input(soon, true, Some(TypedBy::Someone));
        assert_eq!(io.typed_just_now(soon), Some(TypedBy::Someone));
    }

    /// A compaction the harness started by itself is a chore, whether it says so before the screen
    /// shows the turn begin or after, and on a loaded machine either can lag by seconds. A turn
    /// somebody typed, one begun long before, or one starting after the mark has lapsed is not it.
    #[test]
    fn a_compaction_the_harness_started_by_itself_is_a_chore() {
        let io = PaneIo::idle(1);
        let said = clock::now();
        io.compacting_by_itself(said);
        let began = said + Duration::from_secs(8);
        assert_eq!(io.turn_started(began), Some(TypedBy::Chore), "said first");
        assert_eq!(io.turn_serial(), 1);

        let next = began + Duration::from_mins(1);
        assert_eq!(io.turn_started(next), None, "the mark is used up");
        io.compacting_by_itself(next + Duration::from_secs(8));
        assert_eq!(io.turn_typed_by(), Some(TypedBy::Chore), "the turn shown first");

        let long_after = next + Duration::from_mins(2);
        io.turn_started(long_after);
        io.compacting_by_itself(long_after + TYPED_TURN);
        assert_eq!(io.turn_typed_by(), None, "a compaction in the middle of a turn");

        let typed = long_after + Duration::from_mins(5);
        io.wrote_input(typed, true, Some(TypedBy::Someone));
        io.compacting_by_itself(typed);
        assert_eq!(io.turn_started(typed + Duration::from_secs(1)), Some(TypedBy::Someone));

        let lapsed = typed + Duration::from_mins(10);
        io.compacting_by_itself(lapsed);
        assert_eq!(io.turn_started(lapsed + TYPED_TURN), None, "the mark lapsed");
        assert_eq!(io.turn_serial(), 5);
    }

    /// The reader counts a turn before the pane's record shows it, so for a moment the record has
    /// the rest from before the turn, whether that began before the typing or after.
    #[test]
    fn a_typed_turn_is_over_only_once_a_rest_has_begun_after_it() {
        const REST_MS: u64 = 1_000_000;
        let a_second = Duration::from_secs(1);
        let io = PaneIo::idle(1);
        let typed = clock::now();
        assert_eq!(io.typed_turn_due_in(REST_MS, typed, REST_MS), None, "nothing typed");
        io.queued_input(typed);
        let due_in = |rested: Duration, since_typed: Duration| {
            let rested_ms = u64::try_from(rested.as_millis()).unwrap();
            io.typed_turn_due_in(REST_MS, typed + since_typed, REST_MS + rested_ms)
        };
        let left = Some(TYPED_TURN.saturating_sub(a_second));
        assert_eq!(due_in(TYPED_TURN * 2, a_second), left, "typed at rest");
        assert_eq!(due_in(a_second, TYPED_TURN * 2), left, "typed at work");
        assert_eq!(due_in(TYPED_TURN, TYPED_TURN), None, "no turn came");
        let set_back_ms = REST_MS - 1;
        assert_eq!(io.typed_turn_due_in(REST_MS, typed + TYPED_TURN, set_back_ms), None);

        let soon = typed + a_second;
        io.turn_started(soon);
        let began_ms = clock::now_ms();
        let rest_before_ms = began_ms.saturating_sub(1_000);
        assert!(io.typed_turn_due_in(rest_before_ms, soon, began_ms).is_some());
        let rest_after_ms = began_ms + 1;
        assert_eq!(io.typed_turn_due_in(rest_after_ms, soon, rest_after_ms), None);
    }

    #[test]
    fn a_turn_somebody_types_into_is_not_only_a_chore() {
        let io = PaneIo::idle(1);
        let typed = clock::now();
        let began = typed + Duration::from_secs(1);
        io.wrote_input(typed, true, Some(TypedBy::Chore));
        io.turn_started(began);
        assert!(io.turn_is_only_a_chore());
        io.wrote_input(began + Duration::from_secs(1), false, Some(TypedBy::Chore));
        assert!(io.turn_is_only_a_chore(), "its Return pressed again");
        for by in [TypedBy::Someone, TypedBy::Doorbell] {
            io.wrote_input(began + Duration::from_secs(2), true, Some(by));
            assert!(!io.turn_is_only_a_chore(), "{by:?}");
        }
    }

    /// A turn handed to another daemon is still the one who typed it started there: a chore's
    /// turn is not the agent going to work, and the prompt hook it fires is the chore's.
    #[test]
    fn a_turn_handed_over_is_still_the_one_who_typed_it() {
        let io = PaneIo::idle(1);
        let typed = clock::now();
        io.wrote_input(typed, true, Some(TypedBy::Chore));
        let began = typed + Duration::from_millis(300);
        assert_eq!(io.turn_started(began), Some(TypedBy::Chore));

        let handed = began + Duration::from_secs(2);
        let (by, ago) = io.carried_turn(handed);
        let taken = PaneIo::idle(1);
        taken.resume_turn(by, ago.and_then(|ago| handed.checked_sub(ago)));
        assert_eq!(taken.turn_typed_by(), Some(TypedBy::Chore));
        let hooked = handed + Duration::from_millis(200);
        assert_eq!(taken.prompted_by(hooked), Some(TypedBy::Chore), "nothing typed since");
    }

    #[test]
    fn an_adopted_group_is_signaled_unless_its_pid_is_now_a_strangers() {
        assert!(adopted_group_is_ours(true, true), "the shell still leads its terminal");
        assert!(adopted_group_is_ours(false, false), "the shell is gone and its pid unused");
        assert!(!adopted_group_is_ours(false, true), "another process has the shell's pid");
    }

    fn heard() -> Heard {
        Heard {
            host: String::new(),
            directory: PathBuf::from("/"),
            reports_directory: false,
            unsent: None,
        }
    }

    /// The queue to the session drops a report when it is full. A directory dropped there must
    /// still reach the pane's record, which a restart restores the pane into.
    #[test]
    fn a_directory_the_queue_dropped_is_sent_at_the_next_check() {
        let (reports, received) = Reports::with_depth(1);
        reports.send(1, Reported::Title("filler".to_string()));
        let mut heard = heard();
        heard.moved_to(PathBuf::from("/tmp"), 1, &reports);
        assert!(
            received
                .try_recv()
                .is_ok_and(|report| report.what == Reported::Title("filler".to_string()))
        );
        heard.moved_to(PathBuf::from("/tmp"), 1, &reports);
        assert_eq!(
            received.try_recv().map(|report| report.what),
            Ok(Reported::Cwd(PathBuf::from("/tmp")))
        );
    }

    #[test]
    fn a_dropped_directory_is_checked_again_even_in_a_quiet_pane() {
        let (reports, _received) = Reports::with_depth(1);
        reports.send(1, Reported::Title("filler".to_string()));
        let mut heard = Heard { reports_directory: true, ..heard() };
        let now = Instant::now();
        assert_eq!(retry_due(None, &heard, now), None, "nothing waiting, nothing scheduled");
        heard.moved_to(PathBuf::from("/tmp"), 1, &reports);
        assert_eq!(retry_due(None, &heard, now), Some(now + CWD_CADENCE));
        let sooner = now + Duration::from_millis(1);
        assert_eq!(retry_due(Some(sooner), &heard, now), Some(sooner), "a check already due");
    }

    #[test]
    fn an_agent_state_the_queue_dropped_is_sent_at_the_next_tick() {
        let (reports, received) = Reports::with_depth(1);
        reports.send(1, Reported::Title("filler".to_string()));
        let working = Reported::Agent {
            agent: Some("claude".to_string()),
            state: proto::AgentState::Working,
            reported: false,
            source: proto::StateSource::Screen,
            unreadable: false,
            prompt_covered_by: None,
            waiting: None,
            screen_wait_ran_out: false,
            again: false,
            answering: false,
        };
        let mut unsent = None;
        publish_agent(&reports, 1, Some(working.clone()), &mut unsent);
        assert!(received.try_recv().is_ok(), "the filler");
        publish_agent(&reports, 1, None, &mut unsent);
        assert_eq!(received.try_recv().map(|report| report.what), Ok(working));
        publish_agent(&reports, 1, None, &mut unsent);
        assert!(received.try_recv().is_err(), "sent once it fitted, and not again");
    }

    #[test]
    fn a_closed_pane_refuses_a_bridge() {
        let io = PaneIo::idle(1);
        io.mark_closed();
        let (bridge, _frames) = Bridge::for_test();
        let refused = io.attach(bridge, None, false).expect_err("a closed pane takes no bridge");
        assert!(refused.reason.contains("closed"), "{}", refused.reason);
    }

    /// A pane whose bridge's window is full, and the bridge's id.
    fn full() -> (Arc<PaneIo>, u64, std::sync::mpsc::Receiver<Vec<u8>>) {
        let io = PaneIo::idle(1);
        let (bridge, frames) = Bridge::for_test();
        let id = bridge.id();
        io.attach(bridge, None, false).expect("attached");
        io.output(&vec![b'x'; usize::try_from(stream::WINDOW).unwrap()], None, None);
        assert!(io.screen().bridge_is_full());
        (io, id, frames)
    }

    /// How long a reader waits on a full window, with a grace far longer than the test, when
    /// `change` happens a moment after it starts waiting.
    fn waited(io: &Arc<PaneIo>, change: impl FnOnce()) -> Duration {
        let waiting = Arc::clone(io);
        let reader = std::thread::spawn(move || {
            let started = Instant::now();
            waiting.wait_for_room(Duration::from_secs(30));
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(20));
        change();
        reader.join().expect("the reader")
    }

    const PROMPT: Duration = Duration::from_secs(5);

    #[test]
    fn a_reader_with_no_bridge_or_room_does_not_wait() {
        let io = PaneIo::idle(1);
        let started = Instant::now();
        io.wait_for_room(Duration::from_secs(30));
        assert!(started.elapsed() < PROMPT, "no bridge, nobody to wait for");
    }

    #[test]
    fn a_reader_waits_out_the_grace_when_nothing_changes() {
        let (io, _, _frames) = full();
        let started = Instant::now();
        io.wait_for_room(Duration::from_millis(50));
        assert!(started.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn credit_ends_the_wait() {
        let (io, id, _frames) = full();
        assert!(waited(&io, || io.acknowledge(id, 1)) < PROMPT);
    }

    #[test]
    fn a_bridge_going_ends_the_wait() {
        let (io, id, _frames) = full();
        assert!(waited(&io, || io.detach(id)) < PROMPT);
    }

    #[test]
    fn a_takeover_ends_the_wait() {
        let (io, _, _frames) = full();
        let (another, _more) = Bridge::for_test();
        assert!(waited(&io, || io.attach(another, None, true).expect("taken over")) < PROMPT);
    }

    #[test]
    fn the_pane_closing_ends_the_wait() {
        let (io, _, _frames) = full();
        assert!(
            waited(&io, || {
                io.close(proto::DetachReason::Closed);
            }) < PROMPT
        );
    }

    #[test]
    fn accepted_input_time_survives_the_clock_running_back() {
        let io = PaneIo::idle(7);
        assert_eq!(io.last_input_at_ms(), None);
        io.record_accepted_input(20);
        io.record_accepted_input(10);
        assert_eq!(io.last_input_at_ms(), Some(20));
    }
}
