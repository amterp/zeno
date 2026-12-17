//! The one thread that notices a pane nobody ever dialed, and one that has stopped painting.
//!
//! `zeno_core::typeable` decides which panes have waited too long for a bridge and
//! `zeno_core::painting` which have been asked for something and answered nothing; this holds
//! the clock and the thread that asks them both, and turns the answers into problems the roster
//! draws and bridges the shell builds surfaces for. Split that way because the deadline is the
//! only part of this a case cannot reach: a fold over (pane, when it started, what time it is
//! now) is testable, and a thread parked on a condvar is not.
//!
//! One thread for the two watches, because they are the same shape of question about the same
//! panes and a second one parked on a second condvar would be two ways to answer it. It sleeps
//! until the earlier of what the two are owed.
//!
//! The asking is here rather than beside the replacement policy because this is the only thing
//! in the process that knows a bridge never arrived. Everything else that asks for one is
//! driven by a bridge *ending*, and a replacement decided on and never started has no exit -
//! so before this, a pane in that state had no bridge for the life of the app process with its
//! agent still running behind it (kan a_2KIPfvt7L).
//!
//! **Only this module raises or clears a pane's problem.** The call sites in `session.rs` do
//! nothing but record into `WAITING` or `PAINTING` and knock, and that is a lock rule rather
//! than a style preference. `raise_problem` takes `PROBLEMS` and then `SESSION`, while
//! `open_channel` runs holding `SESSION` and wants `WAITING` - so a call site that raised while
//! holding either watch would be the other half of an AB/BA deadlock against the thread that
//! accepted a connection. One writer removes the ordering question instead of documenting an
//! answer to it.
//!
//! Both watches are leaves, on the same terms and for the same reason: either may be taken
//! while `SESSION` is held, and nothing may take `SESSION` while holding one. They are also
//! reconciled separately. When going to sleep the watchdog takes `WAITING` before `PAINTING`
//! so a remote log sample can wake it without losing the notification.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

use zeno_core::PaneKey;
use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{clock, log, poison};
use zeno_core::fields;
use zeno_core::painting::{Painting, Reader};
use zeno_core::problems::Severity;
use zeno_core::respawn::{Ended, Ending};
use zeno_core::typeable::{Ask, Waiting};

use crate::session;

/// How long a pane may wait for a bridge before saying so, in milliseconds.
///
/// The contract tier (`crates/zeno-contract/tests/launch.rs`) gives a healthy launch 2.0s after
/// `app.ready` for every bridge to start, attach and paint, so five seconds is about two and a
/// half times the budget a working launch is already known to fit inside - long enough that a
/// machine under load does not get accused, short enough that nobody has typed into a deaf pane
/// and drawn their own conclusions first.
const DEADLINE_MS: u64 = 5_000;

/// The deadline this run is using, in nanoseconds, read from the environment once.
///
/// `ZENO_TYPEABLE_DEADLINE_MS` overrides it, and `0` switches the watch off. It is here
/// rather than in `config.toml` because its reason to exist is the suite: the seam's own tests
/// attach a real daemon and never start a bridge, so every pane in them is genuinely
/// untypeable, and proving that end to end should not cost five seconds of gate. A run that
/// has no bridges to wait for can say so, which is the same knob from the other side.
static DEADLINE: LazyLock<u64> = LazyLock::new(|| {
    let Ok(spelled) = std::env::var("ZENO_TYPEABLE_DEADLINE_MS") else {
        return DEADLINE_MS * 1_000_000;
    };
    match spelled.trim().parse::<u64>() {
        Ok(millis) => {
            log::info("typeable.deadline.overridden", fields! { "millis" => millis.to_string() });
            millis.saturating_mul(1_000_000)
        }
        Err(error) => {
            log::warn(
                "typeable.deadline.unreadable",
                fields! {
                    "value" => spelled,
                    "detail" => error.to_string(),
                    "impact" => format!(
                        "ZENO_TYPEABLE_DEADLINE_MS is not a whole number of milliseconds, so \
                         the default of {DEADLINE_MS}ms is in force and a pane that never \
                         becomes typeable is reported after that instead"
                    ),
                    "check" => "write a count of milliseconds, or 0 to stop watching for it",
                },
            );
            DEADLINE_MS * 1_000_000
        }
    }
});

/// What a test set in place of the two deadlines above ([`crate::testing`]), in nanoseconds,
/// since the environment is read once per process and a test binary holds many tests.
static SET_DEADLINE: Mutex<Option<u64>> = Mutex::new(None);
static SET_PAINTING_DEADLINE: Mutex<Option<u64>> = Mutex::new(None);

/// The typeable deadline and the painting deadline in force, in nanoseconds.
fn deadlines() -> (u64, u64) {
    let typeable = *poison::lock(&SET_DEADLINE, "deadline");
    let painting = *poison::lock(&SET_PAINTING_DEADLINE, "painting-deadline");
    (typeable.unwrap_or(*DEADLINE), painting.unwrap_or(*PAINTING_DEADLINE))
}

pub(crate) fn set_typeable_deadline(deadline: Duration) {
    *poison::lock(&SET_DEADLINE, "deadline") = Some(nanos(deadline));
    KNOCK.notify_all();
}

pub(crate) fn set_painting_deadline(deadline: Duration) {
    *poison::lock(&SET_PAINTING_DEADLINE, "painting-deadline") = Some(nanos(deadline));
    KNOCK.notify_all();
}

/// Both deadlines back to the environment's.
pub(crate) fn unset_deadlines() {
    *poison::lock(&SET_DEADLINE, "deadline") = None;
    *poison::lock(&SET_PAINTING_DEADLINE, "painting-deadline") = None;
    KNOCK.notify_all();
}

fn nanos(deadline: Duration) -> u64 {
    u64::try_from(deadline.as_nanos()).unwrap_or(u64::MAX)
}

/// The panes being waited on, and the door the thread is knocked on.
///
/// A leaf lock: nothing is called while it is held. See the module comment for why that
/// matters rather than merely being tidy.
static WAITING: Mutex<Waiting> = Mutex::new(Waiting::new());

/// The panes that owe output, on the same terms as `WAITING` beside it.
static PAINTING: Mutex<Painting> = Mutex::new(Painting::new());

static KNOCK: Condvar = Condvar::new();
static WATCHING: AtomicBool = AtomicBool::new(false);

/// How long a pane may owe output before its silence is worth reporting, in milliseconds.
///
/// Ten seconds, and the number is chosen by the false alarm rather than by the healthy case. A
/// working pane answers a keystroke in milliseconds, so any deadline at all catches a freeze;
/// what sets the floor is the longest an honest pane can paint nothing after input, which is a
/// program that turned echo off and is waiting for a password. Ten seconds is past any password
/// anybody types, and still two orders of magnitude better than the sixteen minutes of frozen
/// pane this was written for.
const PAINTING_DEADLINE_MS: u64 = 10_000;

/// The deadline this run watches painting on, in nanoseconds, read from the environment once.
///
/// `ZENO_PAINTING_DEADLINE_MS` overrides it and `0` switches the watch off, on the same terms
/// as the two knobs beside it: a suite proving this end to end should not cost ten seconds of
/// gate, and a run with no output to wait for should be able to say so.
static PAINTING_DEADLINE: LazyLock<u64> = LazyLock::new(|| {
    let Ok(spelled) = std::env::var("ZENO_PAINTING_DEADLINE_MS") else {
        return PAINTING_DEADLINE_MS * 1_000_000;
    };
    match spelled.trim().parse::<u64>() {
        Ok(millis) => {
            log::info("painting.deadline.overridden", fields! { "millis" => millis.to_string() });
            millis.saturating_mul(1_000_000)
        }
        Err(error) => {
            log::warn(
                "painting.deadline.unreadable",
                fields! {
                    "value" => spelled,
                    "detail" => error.to_string(),
                    "impact" => format!(
                        "ZENO_PAINTING_DEADLINE_MS is not a whole number of milliseconds, so \
                         the default of {PAINTING_DEADLINE_MS}ms is in force and a pane that \
                         stops painting is reported after that instead"
                    ),
                    "check" => "write a count of milliseconds, or 0 to stop watching for it",
                },
            );
            PAINTING_DEADLINE_MS * 1_000_000
        }
    }
});

/// A pane's socket is bound, so its bridge is expected from now.
pub(crate) fn opened(pane: PaneKey) {
    let at_ns = clock::monotonic_now();
    poison::lock(&PAINTING, "painting").opened(&pane, at_ns);
    poison::lock(&WAITING, "typeable").opened(pane, at_ns);
    start();
}

/// A pane's bridge ended, so the wait restarts - and this time it knows why.
///
/// The whole difference between "look in the run log" and a sentence naming what happened and
/// what releases it. A pane that stays dark after this says so on its own row five seconds
/// later, which is the one surface a person actually sees.
///
/// A bridge another window took the pane from also tells the painting watch: what is typed here
/// still reaches the agent, and what it paints goes to that window.
pub(crate) fn ended(pane: PaneKey, ended: Ended) {
    if ended.ending == Ending::TakenOver {
        poison::lock(&PAINTING, "painting").drawn_elsewhere(&pane);
    }
    poison::lock(&WAITING, "typeable").ended(pane, clock::monotonic_now(), ended);
    start();
}

/// A surface was torn down to be built again, so its bridge has to dial again.
pub(crate) fn restarted(pane: PaneKey) {
    poison::lock(&WAITING, "typeable").restarted(pane, clock::monotonic_now());
    start();
}

/// Records an ask for a bridge, and answers whether it was made (`typeable::Waiting::ask`).
pub(crate) fn ask(pane: &PaneKey, ask: Ask) -> bool {
    poison::lock(&WAITING, "typeable").ask(pane, ask)
}

/// The shell started a bridge for this pane's latest ask, so the asking is timed from now.
pub(crate) fn started(pane: &PaneKey) {
    poison::lock(&WAITING, "typeable").started(pane, clock::monotonic_now());
    KNOCK.notify_all();
}

/// This daemon answers again, so every pane of its nothing has dialed waits again from now.
/// Answers which of them to ask for (`typeable::Waiting::reconnected`).
pub(crate) fn reconnected(daemon: &DaemonId) -> Vec<PaneKey> {
    let unstarted = poison::lock(&WAITING, "typeable").reconnected(daemon, clock::monotonic_now());
    KNOCK.notify_all();
    unstarted
}

/// A bridge dialed in.
pub(crate) fn typeable(pane: &PaneKey) {
    poison::lock(&PAINTING, "painting").dialed(pane, clock::monotonic_now());
    poison::lock(&WAITING, "typeable").typeable(pane);
    KNOCK.notify_all();
}

/// Something reached this pane, so it owes output.
///
/// A pane that already owes output has a deadline, so another write need not wake the watchdog.
pub(crate) fn input_written(pane: &PaneKey, sent_at_ns: u64) {
    let mut painting = poison::lock(&PAINTING, "painting");
    let news = painting.input_written(pane, sent_at_ns, clock::monotonic_now());
    drop(painting);
    if news {
        start();
    }
}

/// The pane painted, so it owes nothing.
///
/// Arrives up to four times a second per pane while one is painting, and the overwhelmingly
/// common case is a pane that owed nothing - so the same rule as above, from the other side:
/// nothing that changes what the clock owes, nothing to wake anybody for.
pub(crate) fn painted(pane: &PaneKey) {
    let mut painting = poison::lock(&PAINTING, "painting");
    let news = painting.painted(pane, clock::monotonic_now());
    drop(painting);
    if news {
        KNOCK.notify_all();
    }
}

/// Whether a pane's program has stopped reading its input, as its daemon says, so that a silence
/// it explains is not blamed on the pane's bridge.
pub(crate) fn stopped_reading(pane: &PaneKey, reader: Option<Reader>) {
    let news =
        poison::lock(&PAINTING, "painting").stopped_reading(pane, reader, clock::monotonic_now());
    if news {
        KNOCK.notify_all();
    }
}

/// Whether this daemon is answering, so that its panes are not blamed for a machine's silence.
pub(crate) fn daemon_away(daemon: &DaemonId, away: bool) {
    poison::lock(&PAINTING, "painting").daemon_away(daemon, away);
    KNOCK.notify_all();
}

pub(crate) fn remote_log(daemon: &DaemonId, daemon_mono_ns: u64, received_ns: u64) {
    let delay = poison::lock(&PAINTING, "painting").remote_log(daemon, daemon_mono_ns, received_ns);
    if delay {
        let _waiting = poison::lock(&WAITING, "typeable");
        start();
    }
}

pub(crate) fn link_ended(daemon: &DaemonId) {
    poison::lock(&PAINTING, "painting").link_ended(daemon);
    let _waiting = poison::lock(&WAITING, "typeable");
    KNOCK.notify_all();
}

pub(crate) fn link_delayed(daemon: &DaemonId) -> bool {
    poison::lock(&PAINTING, "painting").link_delayed(daemon)
}

/// The pane is gone, so nothing is owed about it.
pub(crate) fn closed(pane: &PaneKey) {
    poison::lock(&WAITING, "typeable").closed(pane);
    poison::lock(&PAINTING, "painting").closed(pane);
    KNOCK.notify_all();
}

/// The pane was hidden, so it has no bridge and nothing is owed about its painting. Told on
/// every prune that finds it hidden, so the clock is woken only when that changed something.
pub(crate) fn hidden(pane: &PaneKey) {
    if poison::lock(&PAINTING, "painting").hidden(pane) {
        KNOCK.notify_all();
    }
}

/// Which panes the window is drawing, straight from the view it just published.
///
/// Nothing is started here. A pane the window began drawing waits a full deadline from now,
/// so there is never anything to say at this moment - and a run that has opened no pane
/// should not gain a thread for having published a view of nothing.
pub(crate) fn showing(visible: BTreeSet<PaneKey>) {
    poison::lock(&PAINTING, "painting").showing(visible.clone());
    poison::lock(&WAITING, "typeable").showing(visible, clock::monotonic_now());
    KNOCK.notify_all();
}

/// Forgets every pane being waited on, for a process starting over.
///
/// The thread stays. It is parked on the condvar with nothing owed, which is what it does
/// between panes anyway, and stopping it would mean a way to start a second one - which is a
/// mechanism nothing in a shipped window would ever use.
pub(crate) fn forget_everything() {
    *poison::lock(&WAITING, "typeable") = Waiting::new();
    *poison::lock(&PAINTING, "painting") = Painting::new();
    KNOCK.notify_all();
}

/// Starts the thread that watches the clock, once per process.
///
/// Lazily, because a run that never opens a pane should not carry a thread, and parked on a
/// condvar rather than ticking, because a window whose panes are all typeable has nothing for
/// it to do and an idle window should cost no wakeups at all.
fn start() {
    if WATCHING.swap(true, Ordering::AcqRel) {
        KNOCK.notify_all();
        return;
    }
    std::thread::spawn(watch);
}

fn watch() {
    loop {
        let (deadline, painting_deadline) = deadlines();
        let reported = {
            let mut waiting = poison::lock(&WAITING, "typeable");
            waiting.reconcile(clock::monotonic_now(), deadline)
        };
        for problem in reported.raise {
            session::problems::raise_problem_with_remedy(
                &problem.key,
                problem.severity,
                &problem.detail,
                problem.remedy.as_ref(),
            );
        }
        for (key, why) in reported.clear {
            session::problems::clear_problem(&key, why.as_str());
        }
        // Outside the lock, like the two above and for the same reason: this reaches `SESSION`
        // and publishes, and publishing comes back through `showing` for `WAITING`.
        for pane in reported.stalled {
            session::bridge_stalled(&pane, deadline);
        }

        // The other watch, from a lock taken and dropped on its own. A warning rather than an
        // error: severity here decides whether a closed sidebar is forced open, and this is a
        // condition that may clear by itself and can be raised about a pane that turns out to
        // have been fine.
        let painted = {
            let mut painting = poison::lock(&PAINTING, "painting");
            painting.reconcile(clock::monotonic_now(), painting_deadline)
        };
        for daemon in painted.delayed_links {
            session::ssh_latency::delivery_delayed(&daemon);
        }
        for (key, why) in painted.clear {
            session::problems::clear_problem(&key, why.as_str());
        }
        for (key, detail, remedy) in painted.raise {
            session::problems::raise_problem_with_remedy(
                &key,
                Severity::Warning,
                &detail,
                remedy.as_ref(),
            );
        }

        // Asked again under the guard this waits on, rather than reused from above. A pane
        // opened while those problems were being published would otherwise be slept through -
        // its knock lands while nobody is waiting, and on a quiet window nothing else arrives
        // to wake this up. Holding the lock across the wait is what makes a later knock
        // reliable.
        //
        let waiting = poison::lock(&WAITING, "typeable");
        let owed = poison::lock(&PAINTING, "painting")
            .next_wake(clock::monotonic_now(), painting_deadline);
        let sleep = match (waiting.next_wake(clock::monotonic_now(), deadline), owed) {
            (Some(waited), Some(owed)) => Some(waited.min(owed)),
            (waited, owed) => waited.or(owed),
        };
        match sleep {
            Some(nanos) => drop(KNOCK.wait_timeout(waiting, Duration::from_nanos(nanos))),
            // Nothing more happens on the clock alone: every pane still waiting is already
            // reported, and everything that can change that knocks.
            None => drop(KNOCK.wait(waiting)),
        }
    }
}
