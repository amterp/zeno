//! Commands the daemon runs at set times (`muster schedule`, `docs/cli/schedule.md`).
//!
//! A schedule is a command and when it is due: once, or at each time a cron expression takes.
//! The daemon keeps them in a file beside its socket ([`store`]), so they outlive it, and one
//! thread here, `schedules`, starts each when it is due and takes note of how it ended. The
//! command runs under a process of its own ([`run`]), so that it ends, and is recorded, whatever
//! becomes of the daemon meanwhile.
//!
//! A due time runs at most once. It is written down as started, and as no longer due, before
//! its command is started: a daemon that dies between the two records a run that never began,
//! and never one that began twice.
//!
//! Three locks are involved and none is held with another: the schedules' own, the session's,
//! which says what a schedule's pane is doing, and the messages', which a failure is told
//! through.

mod config;
mod run;
mod store;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::Thread;
use std::time::Duration;

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::schedule::{self as rules, Cron, Due};
use muster_core::telemetry::event::{ErrorCode, Subsystem};
use muster_daemon_proto as proto;
use muster_lua::host::system_utc_offset_s;
use proto::schedule_request::{self, Ask};

pub(crate) use run::runner;
use run::{Files, Standing};
use store::{Loaded, Ran, Record, Running, Source, State, Trigger, When};

use crate::clock;
use crate::persist;
use crate::session::{PaneStanding, Reply, RunPlaces, Shared};
use crate::settle::{self, Round};

/// How often a run that is going is looked at.
const POLL: Duration = Duration::from_millis(200);
/// How often a pane that a schedule waits on is looked at: one that is closed and may be
/// reopened, or one a starting daemon has yet to bring back.
const PANE_POLL: Duration = Duration::from_secs(2);
/// The longest the thread sleeps. A machine that slept, or a clock that was set, moves the
/// time under it, and this is how soon it finds out.
const IDLE: Duration = Duration::from_secs(30);
/// How long a schedule for one time is kept after it ended, for `muster schedule show`.
const KEEP_ENDED_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_SCHEDULES: usize = 512;
/// How much of a failed command's standard error a banner quotes.
const TOLD_STDERR_LINES: usize = 5;
const TOLD_STDERR_BYTES: usize = 400;

#[derive(Debug)]
pub(crate) struct Schedules {
    path: PathBuf,
    runs: PathBuf,
    held: Mutex<Held>,
    thread: Arc<OnceLock<Thread>>,
    round: Round,
    /// Set for a handoff: nothing is started, collected or written.
    frozen: AtomicBool,
    stopped: AtomicBool,
    forgotten: Arc<Mutex<Vec<String>>>,
}

#[derive(Debug, Default)]
struct Held {
    records: Vec<Record>,
    /// Why the schedules cannot be used, when they cannot: their file is a newer daemon's, or
    /// cannot be read.
    off: Option<String>,
    /// Runners this daemon started, kept until they have exited so that each is reaped.
    children: Vec<Child>,
    /// Whether a run whose schedule is gone may still be going, with files to remove after it.
    orphans: bool,
}

/// What the session tells the schedules: a pane that can no longer be reopened.
#[derive(Debug, Clone)]
pub(crate) struct Observer {
    forgotten: Arc<Mutex<Vec<String>>>,
    thread: Arc<OnceLock<Thread>>,
}

impl Observer {
    /// Called under the session's lock, so it only leaves word for the thread.
    pub(crate) fn forgotten(&self, pane: &str) {
        poison::lock(&self.forgotten, "daemon.schedules.forgotten").push(pane.to_string());
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }
}

/// What the person is told when a schedule did not do what it was for.
#[derive(Debug)]
struct Told {
    id: String,
    body: String,
}

impl Schedules {
    pub(crate) fn new(socket: &Path) -> Schedules {
        Schedules {
            path: store::path_for(socket),
            runs: store::runs_for(socket),
            held: Mutex::new(Held::default()),
            thread: Arc::new(OnceLock::new()),
            round: Round::default(),
            frozen: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            forgotten: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(crate) fn observer(&self) -> Observer {
        Observer { forgotten: Arc::clone(&self.forgotten), thread: Arc::clone(&self.thread) }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "daemon.schedules")
    }

    /// Reads the file and starts the thread. Called once the daemon serves, when no other
    /// daemon writes the file.
    pub(crate) fn start(&self, shared: Weak<Shared>) {
        self.load();
        let (round, entry) = (self.round.clone(), self.round.start());
        let started = std::thread::Builder::new().name("schedules".to_string()).spawn(move || {
            entry.here();
            serve(&shared, &round);
        });
        match started {
            Ok(handle) => {
                let _ = self.thread.set(handle.thread().clone());
            }
            Err(error) => log::error(
                "schedule.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "no scheduled command is run by this daemon, and none is marked \
                                 missed; each stays due until a daemon with the thread reads it",
                    "check" => "whether the daemon is out of threads",
                },
            ),
        }
    }

    fn load(&self) {
        let mut held = self.held();
        match store::load(&self.path) {
            Loaded::Records(records) => held.records = records,
            Loaded::Newer(version) => {
                log::error(
                    "schedule.file_newer",
                    fields! {
                        "path" => self.path.display(),
                        "version" => version,
                        "impact" => "no scheduled command is run by this daemon, and \
                                     `muster schedule` is refused: the file is left as a newer \
                                     Muster wrote it",
                        "check" => "which Muster wrote the file, and run that one or newer",
                    },
                );
                held.off = Some(format!(
                    "this daemon's schedules were written by a newer Muster (format {version}, \
                     and this one reads up to {}): update Muster to use them",
                    store::VERSION
                ));
            }
            Loaded::Corrupt(why) => {
                let aside = persist::move_aside(&self.path, "corrupt");
                log::error(
                    "schedule.file_corrupt",
                    fields! {
                        "path" => self.path.display(),
                        "error" => why,
                        "moved_to" => aside.as_ref().map_or_else(
                            |error| format!("nowhere: {error}"),
                            |aside| aside.display().to_string(),
                        ),
                        "impact" => "every schedule this daemon held is gone from it, and none \
                                     of them runs; the file was moved aside for a person to read",
                        "check" => "the moved file, and add again the schedules it names",
                    },
                );
                if aside.is_err() {
                    held.off = Some(format!(
                        "this daemon's schedules file, {}, is damaged and could not be moved \
                         aside",
                        self.path.display()
                    ));
                }
            }
            Loaded::Unreadable(why) => {
                log::error(
                    "schedule.file_unreadable",
                    fields! {
                        "path" => self.path.display(),
                        "error" => &why,
                        "impact" => "no scheduled command is run by this daemon, and \
                                     `muster schedule` is refused",
                        "check" => "the file's permissions and the disk it is on, then restart \
                                    the daemon",
                    },
                );
                held.off = Some(format!(
                    "this daemon's schedules file, {}, could not be read: {why}",
                    self.path.display()
                ));
            }
        }
        // What a daemon before this one left: files of runs whose schedule is gone.
        held.orphans = true;
    }

    fn nudge(&self) {
        settle::handed_off();
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn visit(&self) -> settle::Came<'_> {
        let asked = self.round.ask(false);
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
        Box::new(move || self.round.came_round(asked))
    }

    /// Stops starting and collecting runs, for a handoff, and leaves the file as the daemon
    /// taking over is to read it. False when the file could not be written.
    pub(crate) fn freeze(&self) -> bool {
        self.frozen.store(true, Ordering::SeqCst);
        // Taking the lock waits out a pass that began before the flag was set.
        let held = self.held();
        if held.off.is_some() {
            return true;
        }
        match store::save(&self.path, &held.records) {
            Ok(()) => true,
            Err(error) => {
                drop(held);
                self.frozen.store(false, Ordering::SeqCst);
                log::error(
                    "schedule.not_saved",
                    fields! {
                        "path" => self.path.display(),
                        "error" => error,
                        "impact" => "the handoff is refused: the new daemon would read \
                                     schedules older than the ones this daemon holds, and could \
                                     run a command a second time",
                        "check" => "the disk the file is on, then ask for the handoff again",
                    },
                );
                false
            }
        }
    }

    /// Runs schedules again, after a handoff that failed.
    pub(crate) fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
        self.nudge();
    }

    /// Ends the thread. Runs that are going are left to end: the next daemon reads how.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }

    /// Why nothing may be changed now, if nothing may. Asked with the records held: a handoff
    /// freezes under that lock, so a change let through here is in the file it hands over.
    fn closed(&self, held: &Held) -> Option<Reply> {
        if let Some(off) = &held.off {
            return Some(Reply::refused(off.clone()));
        }
        self.frozen.load(Ordering::SeqCst).then(|| Reply::refused(crate::session::HANDING_OVER))
    }

    fn save(&self, held: &Held) -> std::io::Result<()> {
        store::save(&self.path, &held.records)
    }

    /// One look at every schedule. Says how long until the next is needed.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass under one lock: collect, decide, save, then start what was written down"
    )]
    fn pass(&self, shared: &Arc<Shared>, badges: &mut HashMap<String, String>) -> Duration {
        let now_ms = clock::now_ms();
        let bound: Vec<String> = {
            let held = self.held();
            let mut bound: Vec<String> =
                held.records.iter().filter_map(|record| record.pane.clone()).collect();
            bound.sort();
            bound.dedup();
            bound
        };
        let (places, standings) = {
            let session = shared.lock();
            let standings: HashMap<String, PaneStanding> = bound
                .into_iter()
                .map(|pane| {
                    let standing = session.pane_standing(&pane);
                    (pane, standing)
                })
                .collect();
            (session.run_places(), standings)
        };
        let forgotten =
            std::mem::take(&mut *poison::lock(&self.forgotten, "daemon.schedules.forgotten"));

        let mut held = self.held();
        if self.frozen.load(Ordering::SeqCst) || held.off.is_some() {
            return IDLE;
        }
        let mut told = Vec::new();
        let mut changed = false;
        let mut sleep = IDLE;

        held.children.retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_)) | Err(_)));

        // Panes that are gone take their schedules with them.
        let gone = |record: &Record| {
            record.pane.as_ref().is_some_and(|pane| {
                forgotten.contains(pane) || matches!(standings.get(pane), Some(PaneStanding::Gone))
            })
        };
        let (cancelled, kept): (Vec<Record>, Vec<Record>) =
            std::mem::take(&mut held.records).into_iter().partition(gone);
        held.records = kept;
        for record in cancelled {
            changed = true;
            held.orphans |= record.running.is_some();
            log::info(
                "schedule.cancelled",
                fields! {
                    "id" => record.id,
                    "pane" => record.pane.unwrap_or_default(),
                    "why" => "its pane closed and can no longer be reopened",
                },
            );
        }

        // Runs that have ended. Their files go once what they said is on disk: a daemon that
        // stopped between the two would find a run with no files and call it lost.
        let mut collected = Vec::new();
        for record in &mut held.records {
            let Some(running) = &record.running else { continue };
            let files = Files::of(&self.runs, &record.run_file_id(), running.run);
            let ran = match run::standing(&files) {
                Standing::Running => {
                    sleep = sleep.min(POLL);
                    continue;
                }
                Standing::Ended(result) => Ran {
                    ran_at_ms: running.started_at_ms,
                    // No later than now: the runner measured how long its command took, not
                    // when by the daemon's clock it ended.
                    finished_at_ms: running
                        .started_at_ms
                        .saturating_add(result.ran_for_ms)
                        .min(now_ms.max(running.started_at_ms)),
                    exit_code: result.exit_code,
                    signal: result.signal,
                    failure: result.failure,
                    stderr_tail: result.stderr_tail,
                    trigger: running.trigger,
                },
                Standing::Lost(why) => lost(running, now_ms, why),
            };
            collected.push(files);
            told.extend(ended(shared, record, ran));
            changed = true;
        }

        // Schedules for one time that ended long enough ago. Before any due time is looked at:
        // what is to start is remembered by where it stands among the records.
        let before = held.records.len();
        held.records.retain(|record| {
            record.ended_at_ms().is_none_or(|ended| now_ms.saturating_sub(ended) < KEEP_ENDED_MS)
                || record.running.is_some()
        });
        changed |= held.records.len() != before;

        // Due times.
        let mut starting = Vec::new();
        for (index, record) in held.records.iter_mut().enumerate() {
            let Some(due_at_ms) = record.next_due_at_ms else { continue };
            // A schedule whose pane is closed, or not back yet, waits for it: its command is
            // about that pane.
            if let Some(pane) = &record.pane
                && !matches!(standings.get(pane), Some(PaneStanding::Open { .. }))
            {
                sleep = sleep.min(PANE_POLL);
                continue;
            }
            if now_ms < due_at_ms {
                sleep = sleep.min(Duration::from_millis(due_at_ms - now_ms));
                continue;
            }
            if record.running.is_some() && record.is_once() {
                // Somebody ran it by hand just before it was due. Its due time is judged when
                // that run ends.
                sleep = sleep.min(POLL);
                continue;
            }
            let oldest_passed_at_ms = due_at_ms;
            let due_at_ms = latest_due(record, oldest_passed_at_ms, now_ms);
            let decided = rules::due(due_at_ms, now_ms, record.catch_up_ms);
            let next_after_now = |record: &Record| match &record.when {
                When::Once { .. } => None,
                When::Cron(cron) => Cron::parse(cron)
                    .ok()
                    .and_then(|cron| cron.next_after(now_ms, &system_utc_offset_s)),
            };
            match decided {
                Due::Wait => {}
                Due::Fire { .. } if record.running.is_some() => {
                    record.skipped_running_count += 1;
                    record.next_due_at_ms = next_after_now(record);
                    changed = true;
                    log::warn(
                        "schedule.skipped_running",
                        fields! {
                            "id" => &record.id,
                            "due_at_ms" => due_at_ms,
                            "impact" => "the command was not run at this due time, because its \
                                         run before was still going",
                            "check" => "`muster schedule show` for when that run started, and \
                                        whether the command hangs or takes longer than the gap \
                                        between its due times",
                        },
                    );
                }
                Due::Fire { caught_up } => {
                    if due_at_ms != oldest_passed_at_ms {
                        record.missed_count += 1;
                        record.last_missed_at_ms = Some(oldest_passed_at_ms);
                        log::warn(
                            "schedule.missed",
                            fields! {
                                "id" => &record.id,
                                "due_at_ms" => oldest_passed_at_ms,
                                "late_ms" => now_ms - oldest_passed_at_ms,
                                "catch_up_ms" => record.catch_up_ms,
                                "impact" => "the command runs once, for the newest due time \
                                             passed, and not for this one or any between",
                                "check" => "whether the daemon was stopped or the machine \
                                            asleep then",
                            },
                        );
                    }
                    record.next_due_at_ms = next_after_now(record);
                    let trigger = if caught_up { Trigger::CatchUp } else { Trigger::Due };
                    begin(record, trigger, now_ms);
                    starting.push(index);
                    changed = true;
                }
                Due::Missed => {
                    record.missed_count += 1;
                    record.last_missed_at_ms = Some(due_at_ms);
                    record.next_due_at_ms = next_after_now(record);
                    changed = true;
                    log::warn(
                        "schedule.missed",
                        fields! {
                            "id" => &record.id,
                            "due_at_ms" => due_at_ms,
                            "late_ms" => now_ms - due_at_ms,
                            "catch_up_ms" => record.catch_up_ms,
                            "impact" => "the command was not run for this due time",
                            "check" => "whether the daemon was stopped or the machine asleep \
                                        then; `--catch-up` lets a late run happen",
                        },
                    );
                    if record.is_once() {
                        record.state = State::Missed;
                        told.push(Told { id: record.id.clone(), body: missed(record, now_ms) });
                    }
                }
            }
            if record.next_due_at_ms.is_none()
                && record.state == State::Pending
                && record.running.is_none()
            {
                // A cron expression with nothing left to take.
                record.state = State::Done;
            }
            if let Some(next_ms) = record.next_due_at_ms {
                sleep = sleep.min(Duration::from_millis(next_ms.saturating_sub(now_ms)));
            }
        }

        let saved = if changed { self.save(&held) } else { Ok(()) };
        if let Err(error) = &saved {
            log::error(
                "schedule.not_saved",
                fields! {
                    "path" => self.path.display(),
                    "error" => error,
                    "impact" => "what the schedules came to in this pass is not on disk; a \
                                 command due now is recorded as failed and not run, since a \
                                 daemon reading the older file would run it again",
                    "check" => "the disk the file is on and its permissions",
                },
            );
            // Left for the daemon that reads the older file, and swept here once a save lands.
            held.orphans |= !collected.is_empty();
        } else {
            for files in collected {
                files.remove();
            }
        }
        for index in starting {
            let Held { records, children, .. } = &mut *held;
            let failure = match &saved {
                Err(error) => {
                    Some(format!("was not started: its start could not be written down ({error})"))
                }
                Ok(()) => self.launch(&records[index], &places, &standings, children).err(),
            };
            match failure {
                None => {
                    sleep = sleep.min(POLL);
                    log::info(
                        "schedule.fired",
                        fields! { "id" => &records[index].id, "run" => records[index].runs },
                    );
                }
                Some(failure) => {
                    let ran = failed_to_start(&records[index], now_ms, failure);
                    told.extend(ended(shared, &mut records[index], ran));
                    let _ = self.save(&held);
                }
            }
        }

        if held.orphans {
            let kept: Vec<Files> = held
                .records
                .iter()
                .filter_map(|record| {
                    let running = record.running.as_ref()?;
                    Some(Files::of(&self.runs, &record.run_file_id(), running.run))
                })
                .collect();
            held.orphans = run::sweep(&self.runs, &kept);
            if held.orphans {
                sleep = sleep.min(PANE_POLL);
            }
        }

        let wanted = wanted_badges(&held.records, &standings);
        drop(held);

        // A handoff that began since the lock was dropped leaves the badges to the daemon taking
        // over. What failed is still told: that daemon reads a record that says it already was.
        if !self.frozen.load(Ordering::SeqCst) && draw(shared, badges, wanted) {
            sleep = sleep.min(PANE_POLL);
        }
        for told in told {
            tell(shared, &told);
        }
        sleep
    }

    /// Starts the run a record was just marked with.
    fn launch(
        &self,
        record: &Record,
        places: &RunPlaces,
        standings: &HashMap<String, PaneStanding>,
        children: &mut Vec<Child>,
    ) -> Result<(), String> {
        let Some(running) = &record.running else { return Ok(()) };
        let Some(runner) = &places.runner else {
            return Err("was not started: the daemon could not find its own program".to_string());
        };
        let pane = record.pane.as_deref().and_then(|pane| match standings.get(pane) {
            Some(PaneStanding::Open { name, callsign }) => {
                Some(crate::spawn::Which { pane, name: name.as_str(), callsign: callsign.as_str() })
            }
            _ => None,
        });
        let environment = crate::spawn::run_environment(
            &places.inherited,
            &places.bins,
            &places.reachable,
            pane,
            record.window_socket.as_deref(),
        );
        let files = Files::of(&self.runs, &record.run_file_id(), running.run);
        let starting = run::Starting {
            runner,
            argv: &record.argv,
            cwd: &record.cwd,
            environment: &environment,
        };
        match run::start(&files, &starting) {
            Ok(child) => {
                children.push(child);
                Ok(())
            }
            Err(error) => {
                files.remove();
                Err(format!("was not started: {error}"))
            }
        }
    }

    /// Answers a `muster schedule` request.
    pub(crate) fn ask(&self, shared: &Arc<Shared>, request: proto::ScheduleRequest) -> Reply {
        let reply = match request.ask {
            Some(Ask::Add(add)) => self.add(shared, add),
            Some(Ask::List(list)) => self.list(shared, &list),
            Some(Ask::Show(show)) => self.show(&show.id),
            Some(Ask::Cancel(cancel)) => self.cancel(&cancel.id),
            Some(Ask::Run(run)) => self.run(shared, &run.id),
            None => Reply::unsupported(),
        };
        self.nudge();
        reply
    }

    #[expect(clippy::too_many_lines, reason = "one check for each way a schedule is refused")]
    fn add(&self, shared: &Arc<Shared>, add: schedule_request::Add) -> Reply {
        use schedule_request::add::When as Asked;
        let now_ms = clock::now_ms();
        let offset = &system_utc_offset_s;
        let when = match add.when {
            Some(Asked::InMs(0)) | None => {
                return Reply::refused("a schedule needs a time: --in, --at or --cron");
            }
            Some(Asked::InMs(in_ms)) => Ok(When::Once { at_ms: now_ms.saturating_add(in_ms) }),
            Some(Asked::At(at)) => {
                rules::parse_at(&at, now_ms, offset).map(|at_ms| When::Once { at_ms })
            }
            Some(Asked::Cron(cron)) => Cron::parse(&cron).map(|_| When::Cron(cron)),
        };
        let when = match when {
            Ok(when) => when,
            Err(why) => return Reply::refused(why),
        };
        let next_due_at_ms = match &when {
            When::Once { at_ms } => Some(*at_ms),
            When::Cron(cron) => {
                Cron::parse(cron).ok().and_then(|cron| cron.next_after(now_ms, offset))
            }
        };
        if next_due_at_ms.is_none() {
            return Reply::refused("that cron expression takes no time in the next 29 years");
        }
        if add.argv.first().is_none_or(String::is_empty) {
            return Reply::refused("a schedule needs a command to run, after `--`");
        }
        if let Err(why) = rules::check_command(&add.argv) {
            return Reply::refused(why);
        }
        if let Some(id) = &add.id
            && let Err(why) = rules::check_id(id)
        {
            return Reply::refused(why);
        }
        let (pane, home) = {
            let session = shared.lock();
            let pane = match add.pane.as_deref().map(|pane| session.open_pane_called(pane)) {
                Some(Ok(pane)) => Some(pane),
                Some(Err(why)) => return Reply::refused(why),
                None => None,
            };
            (pane, session.run_places().home)
        };
        let cwd = add.cwd.unwrap_or_else(|| home.to_string_lossy().into_owned());
        if !Path::new(&cwd).is_absolute() {
            return Reply::refused(format!("`{cwd}` is not a whole path to run the command in"));
        }

        let mut held = self.held();
        if let Some(refused) = self.closed(&held) {
            return refused;
        }
        let id = add.id.unwrap_or_else(|| new_id(&held.records));
        if held.records.iter().any(|record| record.id == id && record.source == Source::Config) {
            return declared_in_config(&id);
        }
        let before = held.records.clone();
        if let Some(at) = held.records.iter().position(|record| record.id == id) {
            let existing = &held.records[at];
            if existing.holds_id() && !add.replace {
                return Reply::refused(format!(
                    "a schedule called {id} is already there; --replace puts this one in its \
                     place"
                ));
            }
            held.orphans |= existing.running.is_some();
            held.records.remove(at);
        }
        let pending = held.records.iter().filter(|record| record.state == State::Pending).count();
        if pending >= MAX_SCHEDULES {
            held.records = before;
            return Reply::refused(format!(
                "this daemon already holds {MAX_SCHEDULES} schedules, which is as many as it \
                 keeps; cancel one first"
            ));
        }
        let record = Record {
            id,
            source: Source::Runtime,
            source_install: None,
            when,
            catch_up_ms: add.catch_up_ms,
            argv: add.argv,
            cwd,
            pane,
            window_socket: add.window_socket.filter(|socket| !socket.is_empty()),
            created_at_ms: now_ms,
            next_due_at_ms,
            state: State::Pending,
            running: None,
            last_run: None,
            last_missed_at_ms: None,
            missed_count: 0,
            skipped_running_count: 0,
            consecutive_failures: 0,
            runs: 0,
        };
        held.records.push(record.clone());
        if let Err(error) = self.save(&held) {
            held.records = before;
            return not_saved(&self.path, &error);
        }
        log::info(
            "schedule.added",
            fields! {
                "id" => &record.id,
                "next_due_at_ms" => next_due_at_ms.unwrap_or_default(),
                "pane" => record.pane.as_deref().unwrap_or_default(),
            },
        );
        answer(vec![wire(&record, now_ms)])
    }

    fn list(&self, shared: &Arc<Shared>, list: &schedule_request::List) -> Reply {
        // A pane that is closed is still asked about by the id its schedules carry.
        let pane = list
            .pane
            .as_ref()
            .map(|typed| shared.lock().open_pane_called(typed).unwrap_or_else(|_| typed.clone()));
        let held = self.held();
        if let Some(off) = &held.off {
            return Reply::refused(off.clone());
        }
        let now_ms = clock::now_ms();
        let mut records: Vec<&Record> =
            held.records.iter().filter(|record| pane.is_none() || record.pane == pane).collect();
        // What runs next first, then what has ended, the latest first.
        records.sort_by_key(|record| {
            (
                record.next_due_at_ms.is_none(),
                record.next_due_at_ms,
                std::cmp::Reverse(record.ended_at_ms()),
            )
        });
        answer(records.into_iter().map(|record| wire(record, now_ms)).collect())
    }

    fn show(&self, id: &str) -> Reply {
        let held = self.held();
        if let Some(off) = &held.off {
            return Reply::refused(off.clone());
        }
        match schedule_index(&held.records, id) {
            Ok(at) => answer(vec![wire(&held.records[at], clock::now_ms())]),
            Err(reply) => reply,
        }
    }

    fn cancel(&self, id: &str) -> Reply {
        let mut held = self.held();
        if let Some(refused) = self.closed(&held) {
            return refused;
        }
        let at = match schedule_index(&held.records, id) {
            Ok(at) => at,
            Err(reply) => return reply,
        };
        if held.records[at].source == Source::Config {
            return declared_in_config(&held.records[at].id);
        }
        let record = held.records.remove(at);
        if let Err(error) = self.save(&held) {
            held.records.insert(at, record);
            return not_saved(&self.path, &error);
        }
        held.orphans |= record.running.is_some();
        log::info(
            "schedule.cancelled",
            fields! { "id" => &record.id, "why" => "asked", "running" => record.running.is_some() },
        );
        answer(vec![wire(&record, clock::now_ms())])
    }

    fn run(&self, shared: &Arc<Shared>, id: &str) -> Reply {
        let now_ms = clock::now_ms();
        let pane = {
            let held = self.held();
            match schedule_index(&held.records, id) {
                Ok(at) => held.records[at].pane.clone(),
                Err(reply) => return reply,
            }
        };
        let (places, standings) = {
            let session = shared.lock();
            let standings: HashMap<String, PaneStanding> = pane
                .into_iter()
                .map(|pane| {
                    let standing = session.pane_standing(&pane);
                    (pane, standing)
                })
                .collect();
            (session.run_places(), standings)
        };
        let mut held = self.held();
        if let Some(refused) = self.closed(&held) {
            return refused;
        }
        let at = match schedule_index(&held.records, id) {
            Ok(at) => at,
            Err(reply) => return reply,
        };
        if held.records[at].running.is_some() {
            return Reply::refused(format!("schedule {id} is running now; wait for it to end"));
        }
        if let Some(pane) = &held.records[at].pane
            && !matches!(standings.get(pane), Some(PaneStanding::Open { .. }))
        {
            return Reply::refused(format!(
                "schedule {id} belongs to pane {pane}, which is closed; reopen the pane first"
            ));
        }
        let before = held.records[at].clone();
        begin(&mut held.records[at], Trigger::Manual, now_ms);
        if let Err(error) = self.save(&held) {
            held.records[at] = before;
            return not_saved(&self.path, &error);
        }
        let Held { records, children, .. } = &mut *held;
        if let Err(failure) = self.launch(&records[at], &places, &standings, children) {
            let ran = failed_to_start(&records[at], now_ms, failure.clone());
            // Asked for by hand, and answered: the refusal says what a banner would.
            let _ = ended(shared, &mut records[at], ran);
            let _ = self.save(&held);
            return Reply::refused(format!("schedule {id} {failure}"));
        }
        log::info(
            "schedule.fired",
            fields! { "id" => id, "run" => held.records[at].runs, "trigger" => "manual" },
        );
        answer(vec![wire(&held.records[at], now_ms)])
    }
}

fn serve(shared: &Weak<Shared>, round: &Round) {
    // The badge each pane was last given, so that one is drawn only when it changes. A daemon
    // that took panes over took their badges with them, so it starts from what they show.
    let mut badges: Option<HashMap<String, String>> = None;
    // The first look is at once: a daemon that starts may hold due times and runs that ended.
    let mut sleep = Duration::ZERO;
    loop {
        std::thread::park_timeout(round.nap(sleep));
        let begun = round.begin();
        let Some(shared) = shared.upgrade() else { return };
        if shared.schedules.stopped.load(Ordering::SeqCst) {
            round.end(begun);
            return;
        }
        let badges = badges.get_or_insert_with(|| shared.lock().schedule_badges());
        sleep = shared.schedules.pass(&shared, badges);
        if !sleep.is_zero() {
            round.end(begun);
        }
    }
}

/// Marks a record as running a new run.
/// The due time a schedule that is late is judged by. A cron schedule may have passed several
/// of its times while the daemon was stopped, and the oldest alone would decide that all were
/// missed: this is the newest it has passed that its catch-up window still reaches, so the
/// command runs once for that one.
fn latest_due(record: &Record, due_at_ms: u64, now_ms: u64) -> u64 {
    let When::Cron(cron) = &record.when else { return due_at_ms };
    let Ok(cron) = Cron::parse(cron) else { return due_at_ms };
    let window_ms = record.catch_up_ms.max(rules::ON_TIME_MS);
    let mut latest_ms = due_at_ms;
    let mut after_ms = due_at_ms.max(now_ms.saturating_sub(window_ms).saturating_sub(1));
    while let Some(next_ms) = cron.next_after(after_ms, &system_utc_offset_s)
        && next_ms <= now_ms
    {
        latest_ms = next_ms;
        after_ms = next_ms;
    }
    latest_ms
}

fn begin(record: &mut Record, trigger: Trigger, now_ms: u64) {
    record.runs += 1;
    // A number no other run has, and not the count: a schedule cancelled and added again under
    // its id starts counting from nothing while the run it left may still hold its files.
    let run = std::collections::hash_map::RandomState::new().build_hasher().finish();
    record.running = Some(Running { run, started_at_ms: now_ms, trigger });
}

/// [`finish`], with a failure recorded for the usage records.
fn ended(shared: &Shared, record: &mut Record, ran: Ran) -> Option<Told> {
    if !ran.succeeded() {
        shared.telemetry.failed(Subsystem::ScheduleRun, ErrorCode::Failed);
    }
    finish(record, ran)
}

/// Takes down how a run ended. Returns what to tell the person, when it failed and the run
/// before it had not: a command that fails every minute is told of once.
fn finish(record: &mut Record, ran: Ran) -> Option<Told> {
    let succeeded = ran.succeeded();
    record.running = None;
    record.consecutive_failures = if succeeded { 0 } else { record.consecutive_failures + 1 };
    if record.is_once() && record.next_due_at_ms.is_none() {
        record.state = if succeeded { State::Done } else { State::Failed };
    }
    let told = (!succeeded && record.consecutive_failures == 1)
        .then(|| Told { id: record.id.clone(), body: failed(record, &ran) });
    if succeeded {
        log::info("schedule.finished", fields! { "id" => &record.id, "run" => record.runs });
    } else {
        log::warn(
            "schedule.failed",
            fields! {
                "id" => &record.id,
                "run" => record.runs,
                "outcome" => ran.outcome(),
                "consecutive_failures" => record.consecutive_failures,
                "impact" => "the scheduled command did not do what it was for at this time",
                "check" => "`muster schedule show` for the end of what it wrote to its \
                            standard error, and `muster schedule run` to try it again",
            },
        );
    }
    record.last_run = Some(ran);
    told
}

fn lost(running: &Running, now_ms: u64, why: &str) -> Ran {
    Ran {
        ran_at_ms: running.started_at_ms,
        finished_at_ms: now_ms.max(running.started_at_ms),
        exit_code: None,
        signal: None,
        failure: Some(why.to_string()),
        stderr_tail: String::new(),
        trigger: running.trigger,
    }
}

fn failed_to_start(record: &Record, now_ms: u64, failure: String) -> Ran {
    let trigger = record.running.as_ref().map_or(Trigger::Due, |running| running.trigger);
    Ran {
        ran_at_ms: now_ms,
        finished_at_ms: now_ms,
        exit_code: None,
        signal: None,
        failure: Some(failure),
        stderr_tail: String::new(),
        trigger,
    }
}

/// What a banner says of a run that failed. Markdown, as a banner draws it.
fn failed(record: &Record, ran: &Ran) -> String {
    let mut body = format!("Scheduled command `{}` {}.", record.id, ran.outcome());
    let lines: Vec<&str> = ran.stderr_tail.lines().collect();
    let mut quoted = lines[lines.len().saturating_sub(TOLD_STDERR_LINES)..].join("\n");
    if quoted.len() > TOLD_STDERR_BYTES {
        let mut start = quoted.len() - TOLD_STDERR_BYTES;
        while !quoted.is_char_boundary(start) {
            start += 1;
        }
        quoted = quoted.split_off(start);
    }
    if !quoted.trim().is_empty() {
        // A fence longer than any run of backticks in what it holds.
        let fence = if quoted.contains("```") { "~~~~" } else { "```" };
        let _ = write!(body, "\n\n{fence}\n{quoted}\n{fence}");
    }
    let _ = write!(body, "\n\n`muster schedule show {}` has the rest.", record.id);
    body
}

fn missed(record: &Record, now_ms: u64) -> String {
    let due_at_ms = record.last_missed_at_ms.unwrap_or(now_ms);
    let due = rules::format_local(due_at_ms, system_utc_offset_s(due_at_ms));
    let late = muster_core::diagnostics::clock::describe(
        now_ms.saturating_sub(due_at_ms).saturating_mul(1_000_000),
    );
    format!(
        "Schedule `{}` was due at {due} and did not run: it was reached {late} late, with no \
         daemon running or the machine asleep until then.\n\n`--catch-up <duration>` on \
         `muster schedule add` lets a late run happen.",
        record.id
    )
}

fn tell(shared: &Arc<Shared>, told: &Told) {
    if let Err(why) = crate::messages::tell_person_as_muster(shared, &told.body) {
        log::warn(
            "schedule.not_told",
            fields! {
                "id" => &told.id,
                "error" => why,
                "impact" => "no banner says this schedule failed or was missed; the record \
                             and this log are the only places it shows",
                "check" => "`muster schedule show` on this daemon",
            },
        );
    }
}

/// The badge each open pane with schedules should show: when its next is due, and how many
/// more there are. Never the command, which may hold what is not for a sidebar.
fn wanted_badges(
    records: &[Record],
    standings: &HashMap<String, PaneStanding>,
) -> HashMap<String, String> {
    let mut wanted = HashMap::new();
    for (pane, standing) in standings {
        if !matches!(standing, PaneStanding::Open { .. }) {
            continue;
        }
        let of_pane = || records.iter().filter(|record| record.pane.as_ref() == Some(pane));
        let due: Vec<u64> = of_pane().filter_map(|record| record.next_due_at_ms).collect();
        let text = if of_pane().any(|record| record.running.is_some()) {
            "Sched running".to_string()
        } else if let Some(next_ms) = due.iter().min() {
            let clock = rules::format_clock(*next_ms, system_utc_offset_s(*next_ms));
            match due.len() {
                1 => format!("Sched {clock}"),
                more => format!("Sched {clock} +{}", more - 1),
            }
        } else {
            continue;
        };
        wanted.insert(pane.clone(), text);
    }
    wanted
}

/// Brings the panes' badges to `wanted`. True when one could not be drawn yet.
fn draw(
    shared: &Arc<Shared>,
    badges: &mut HashMap<String, String>,
    wanted: HashMap<String, String>,
) -> bool {
    if *badges == wanted {
        return false;
    }
    let mut session = shared.lock();
    let stale: Vec<String> =
        badges.keys().filter(|pane| !wanted.contains_key(*pane)).cloned().collect();
    for pane in stale {
        session.set_schedule_badge(&pane, None);
        badges.remove(&pane);
    }
    let mut undrawn = false;
    for (pane, text) in wanted {
        if badges.get(&pane) == Some(&text) {
            continue;
        }
        if session.set_schedule_badge(&pane, Some(&text)) {
            badges.insert(pane, text);
        } else {
            undrawn = true;
        }
    }
    undrawn
}

fn wire(record: &Record, now_ms: u64) -> proto::Schedule {
    record.to_wire(system_utc_offset_s(record.next_due_at_ms.unwrap_or(now_ms)))
}

fn answer(schedules: Vec<proto::Schedule>) -> Reply {
    Reply {
        detail: Some(Box::new(proto::answer::Detail::Schedules(proto::Schedules { schedules }))),
        ..Reply::done()
    }
}

fn no_schedule(id: &str) -> Reply {
    Reply::not_there(format!("this daemon has no schedule called {id}"))
}

fn declared_in_config(id: &str) -> Reply {
    Reply::refused(format!(
        "schedule '{id}' is declared in config.toml; disable or remove it there"
    ))
}

fn schedule_index(records: &[Record], id: &str) -> Result<usize, Reply> {
    let source = id.strip_suffix(')').and_then(|id| id.split_once(" ("));
    let mut matches: Vec<_> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| match source {
            Some((id, install)) => {
                record.id == id && record.source_install.as_deref() == Some(install)
            }
            None => record.id == id,
        })
        .collect();
    if matches.len() > 1 {
        matches.retain(|(_, record)| record.holds_id());
    }
    match matches.as_slice() {
        [(at, _)] => Ok(*at),
        [] => Err(no_schedule(id)),
        _ => {
            let choices: Vec<_> = matches
                .iter()
                .filter_map(|(_, record)| record.qualified_id())
                .map(|choice| format!("\"{choice}\""))
                .collect();
            Err(Reply::refused(format!(
                "several installs declare schedule {id}; use one of {}",
                choices.join(", ")
            )))
        }
    }
}

fn not_saved(path: &Path, error: &std::io::Error) -> Reply {
    log::error(
        "schedule.not_saved",
        fields! {
            "path" => path.display(),
            "error" => error,
            "impact" => "the request was refused and nothing changed",
            "check" => "the disk the file is on and its permissions",
        },
    );
    Reply::refused(format!("the schedules could not be written to {}: {error}", path.display()))
}

/// An id nobody chose: `s_` and six letters and digits.
fn new_id(records: &[Record]) -> String {
    const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    loop {
        // The standard library's only source of randomness: a hasher's fresh keys.
        let mut bits = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let mut id = String::from("s_");
        for _ in 0..6 {
            let letters = LETTERS.len() as u64;
            id.push(char::from(LETTERS[usize::try_from(bits % letters).unwrap_or(0)]));
            bits /= letters;
        }
        if !records.iter().any(|record| record.id == id) {
            return id;
        }
    }
}

/// A directory for a test's files.
#[cfg(test)]
fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("muster-schedules-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[cfg(test)]
mod tests {
    use super::*;

    fn once(id: &str) -> Record {
        Record {
            id: id.to_string(),
            source: Source::Runtime,
            source_install: None,
            when: When::Once { at_ms: 1000 },
            catch_up_ms: 0,
            argv: vec!["true".to_string()],
            cwd: "/".to_string(),
            pane: None,
            window_socket: None,
            created_at_ms: 0,
            next_due_at_ms: None,
            state: State::Pending,
            running: Some(Running { run: 1, started_at_ms: 1000, trigger: Trigger::Due }),
            last_run: None,
            last_missed_at_ms: None,
            missed_count: 0,
            skipped_running_count: 0,
            consecutive_failures: 0,
            runs: 1,
        }
    }

    fn ran(exit_code: i32, stderr_tail: &str) -> Ran {
        Ran {
            ran_at_ms: 1000,
            finished_at_ms: 1005,
            exit_code: Some(exit_code),
            signal: None,
            failure: None,
            stderr_tail: stderr_tail.to_string(),
            trigger: Trigger::Due,
        }
    }

    #[test]
    fn a_late_cron_schedule_is_judged_by_the_newest_time_it_passed() {
        // Every minute, since a minute starts at the same instant in every time zone.
        const MINUTE_MS: u64 = 60_000;
        let first_ms = 30_000_000 * MINUTE_MS;
        let minutely = |catch_up_ms| Record {
            when: When::Cron("* * * * *".to_string()),
            catch_up_ms,
            ..once("minutely")
        };
        let later_ms = first_ms + 5 * MINUTE_MS + 40_000;

        assert_eq!(latest_due(&minutely(2 * MINUTE_MS), first_ms, later_ms), later_ms - 40_000);
        // Nothing it passed is recent enough: the oldest stands, and is missed.
        assert_eq!(latest_due(&minutely(0), first_ms, later_ms), first_ms);
        assert_eq!(latest_due(&minutely(0), first_ms, first_ms + 5), first_ms);
        assert_eq!(latest_due(&once("once"), first_ms, later_ms), first_ms);
    }

    #[test]
    fn a_failure_is_told_once_until_a_run_succeeds() {
        let mut record = Record { when: When::Cron("* * * * *".to_string()), ..once("often") };
        record.next_due_at_ms = Some(2000);
        assert!(finish(&mut record, ran(1, "")).is_some());
        assert!(finish(&mut record, ran(1, "")).is_none());
        assert_eq!(record.consecutive_failures, 2);
        assert!(finish(&mut record, ran(0, "")).is_none());
        assert_eq!((record.consecutive_failures, record.state), (0, State::Pending));
        assert!(finish(&mut record, ran(1, "")).is_some());
    }

    #[test]
    fn a_schedule_for_one_time_ends_as_its_run_did() {
        let mut done = once("done");
        assert!(finish(&mut done, ran(0, "")).is_none());
        assert_eq!((done.state, done.running.is_some()), (State::Done, false));
        let mut failed = once("failed");
        assert!(finish(&mut failed, ran(2, "")).is_some());
        assert_eq!(failed.state, State::Failed);
        // Run by hand before it was due: it is still to run.
        let mut early = Record { next_due_at_ms: Some(5000), ..once("early") };
        let _ = finish(&mut early, ran(2, ""));
        assert_eq!(early.state, State::Pending);
    }

    #[test]
    fn a_banner_quotes_the_end_of_what_the_command_wrote() {
        let record = once("nightly");
        let body = failed(&record, &ran(2, "one\ntwo\nthree\nfour\nfive\nsix\nseven\n"));
        assert_eq!(
            body,
            "Scheduled command `nightly` exited 2.\n\n```\nthree\nfour\nfive\nsix\nseven\n```\
             \n\n`muster schedule show nightly` has the rest."
        );
        let quiet = failed(&record, &ran(2, ""));
        assert_eq!(
            quiet,
            "Scheduled command `nightly` exited 2.\n\n`muster schedule show nightly` has the \
             rest."
        );
        let long = failed(&record, &ran(2, &"é".repeat(TOLD_STDERR_BYTES)));
        assert!(long.len() < TOLD_STDERR_BYTES + 120);
        let fenced = failed(&record, &ran(2, "```\ncode\n```\n"));
        assert!(fenced.contains("~~~~\n```\ncode\n```\n~~~~"));
    }

    #[test]
    fn a_made_up_id_is_one_a_person_could_have_given() {
        let id = new_id(&[]);
        assert!(id.starts_with("s_") && id.len() == 8, "{id}");
        assert!(rules::check_id(&id).is_ok());
    }

    #[test]
    fn a_pane_shows_when_its_next_schedule_is_due_and_how_many_more() {
        let open = PaneStanding::Open { name: "otter".to_string(), callsign: "otter".to_string() };
        let standings: HashMap<String, PaneStanding> = [
            ("p1".to_string(), open.clone()),
            ("p2".to_string(), PaneStanding::Closed),
            ("p3".to_string(), open),
        ]
        .into();
        let bound = |id: &str, pane: &str, due: Option<u64>, running: bool| Record {
            pane: Some(pane.to_string()),
            next_due_at_ms: due,
            running: running.then_some(Running { run: 1, started_at_ms: 0, trigger: Trigger::Due }),
            ..once(id)
        };
        // 17:15 and 09:00 UTC on a day in 2026; the test reads them in the machine's zone.
        let (late, early) = (1_796_836_500_000, 1_796_806_800_000);
        let clock = |at_ms| rules::format_clock(at_ms, system_utc_offset_s(at_ms));
        let records = vec![
            bound("a", "p1", Some(late), false),
            bound("b", "p1", Some(early), false),
            bound("c", "p1", None, false),
            bound("d", "p2", Some(early), false),
        ];
        let wanted = wanted_badges(&records, &standings);
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted["p1"], format!("Sched {} +1", clock(early)));

        let running = vec![bound("a", "p3", Some(late), true)];
        assert_eq!(wanted_badges(&running, &standings)["p3"], "Sched running");
    }
}
