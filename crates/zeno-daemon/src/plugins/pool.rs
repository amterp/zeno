//! The threads that run plugins' Lua (`docs/lua-plugins.md`, section 4.3).
//!
//! [`Schedule`] says which state runs next, and here a thread runs it. A call that waits on
//! something outside the daemon goes through [`aside`], which gives the state's place to another
//! while it waits: a plugin stuck on a dead disk then holds one thread, and costs the others
//! nothing.

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::crew::{Crew, Lane, Seat, StateId, Taken};
use zeno_lua::host::Clock;
use zeno_lua::instance::{Dues, Instance, Work};

use super::schedule::{Job, Removed, Schedule};
use crate::{clock, settle};

/// What the pool's lock is called in the log.
const POOL: &str = "daemon.plugins.pool";

/// How much sooner than the runtime expects a state has to be due before the runtime is woken for
/// it. The machine's two clocks do not agree to the microsecond.
const SOONER_NS: i128 = 1_000_000;

/// The most states that run at once when nobody has said: half the machine's cores, since agents
/// and builds need the others.
pub(super) fn default_places() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    (cores / 2).clamp(2, 4)
}

/// Has one state run at a time, the next chosen by chance from this number, so that a test can find
/// an order that breaks it and run that order again. Read in a debug build only.
const SEED: &str = "ZENO_PLUGIN_SEED";

pub(super) fn seed() -> Option<u64> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(SEED).ok()?.parse().ok()
}

/// A state at rest, and when it next has something to run by the clock.
struct Resting {
    seat: Seat,
    dues: Dues,
    /// What is due has been queued and has yet to run.
    due_queued: bool,
}

/// A piece of work, which a test that waits for the daemon to be done waits for too.
struct Piece {
    work: Work,
    counted: settle::Entry,
}

struct Held {
    schedule: Schedule<StateId, Resting, Piece>,
    /// How many threads there are, and how many of them wait for work.
    threads: usize,
    idle: usize,
    /// When the runtime was last told that a state is next due, by the monotonic clock.
    told_due_ns: Option<i128>,
    stopping: bool,
    /// Work is let end before a pause, whatever else would hold it up.
    pausing: bool,
}

struct Shared {
    held: Mutex<Held>,
    /// Told when a state can start.
    work: Condvar,
    /// Told when a state comes to rest.
    rest: Condvar,
    clock: Arc<dyn Clock>,
    /// Has the runtime carry on what the states left it, and look at when each is next due.
    wake: Box<dyn Fn() + Send + Sync>,
    /// Whether states may begin anything now. [`Handle::look_again`] tells of a change.
    may_start: Box<dyn Fn() -> bool + Send + Sync>,
}

pub(super) struct Pool(Arc<Shared>);

thread_local! {
    /// What this thread runs, unless it stepped aside.
    static RUNS: RefCell<Option<(Arc<Shared>, StateId)>> = const { RefCell::new(None) };
}

/// Runs `wait`, a call that may wait on something outside the daemon, and lets another state have
/// this one's place meanwhile. It goes on as soon as `wait` returns.
pub(crate) fn aside<T>(wait: impl FnOnce() -> T) -> T {
    let Some((shared, id)) = RUNS.with_borrow_mut(Option::take) else { return wait() };
    shared.set_aside(id, true);
    let _back = Back(Some((shared, id)));
    wait()
}

/// Takes the place back, however the wait ended.
struct Back(Option<(Arc<Shared>, StateId)>);

impl Drop for Back {
    fn drop(&mut self) {
        if let Some((shared, id)) = self.0.take() {
            shared.set_aside(id, false);
            RUNS.set(Some((shared, id)));
        }
    }
}

impl Pool {
    pub(super) fn new(
        places: usize,
        seed: Option<u64>,
        clock: Arc<dyn Clock>,
        wake: impl Fn() + Send + Sync + 'static,
        may_start: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Pool {
        let schedule = seed.map_or_else(|| Schedule::new(places), Schedule::seeded);
        Pool(Arc::new(Shared {
            held: Mutex::new(Held {
                schedule,
                threads: 0,
                idle: 0,
                told_due_ns: None,
                stopping: false,
                pausing: false,
            }),
            work: Condvar::new(),
            rest: Condvar::new(),
            clock,
            wake: Box::new(wake),
            may_start: Box::new(may_start),
        }))
    }

    pub(super) fn handle(&self) -> Handle {
        Handle(Arc::clone(&self.0))
    }
}

/// Reaches the pool while the runtime has it.
pub(super) struct Handle(Arc<Shared>);

impl Handle {
    pub(super) fn look_again(&self) {
        self.0.staff(&mut self.0.held());
    }

    /// Changes how many states run at once.
    pub(super) fn set_places(&self, places: usize) {
        let mut held = self.0.held();
        held.schedule.set_places(places);
        self.0.staff(&mut held);
    }
}

impl Shared {
    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, POOL)
    }

    fn due_ns(&self, dues: Dues) -> Option<i128> {
        let monotonic = self.clock.monotonic();
        let now_ns = i128::try_from(monotonic.as_nanos()).unwrap_or(i128::MAX);
        Some(now_ns + dues.wait_ns(monotonic, self.clock.now_ms())?)
    }

    fn set_aside(self: &Arc<Self>, id: StateId, aside: bool) {
        let mut held = self.held();
        held.schedule.set_aside(id, aside);
        self.staff(&mut held);
    }

    fn can_start(&self, held: &Held) -> bool {
        !held.stopping && held.schedule.can_start() && (held.pausing || (self.may_start)())
    }

    /// Sees that a thread takes the next state that can start. The thread that takes it sees to
    /// the one after.
    fn staff(self: &Arc<Self>, held: &mut Held) {
        if !self.can_start(held) {
            return;
        }
        if held.idle > 0 {
            self.work.notify_one();
            return;
        }
        let shared = Arc::clone(self);
        let spawned =
            std::thread::Builder::new().name("plugin".to_string()).spawn(move || shared.serve());
        match spawned {
            Ok(_) => held.threads += 1,
            Err(error) => log::error(
                "plugin.pool.no_thread",
                fields! {
                    "error" => error,
                    "threads" => held.threads,
                    "impact" => "plugins run on the threads there are, and on none while each of \
                                 those waits",
                    "check" => "whether the daemon is out of threads",
                },
            ),
        }
    }

    /// The life of one thread.
    fn serve(self: Arc<Self>) {
        while let Some(job) = self.next() {
            self.run(job);
        }
    }

    /// The next state to run, or none when this thread is one too many.
    fn next(self: &Arc<Self>) -> Option<Job<StateId, Resting, Piece>> {
        let mut held = self.held();
        loop {
            if self.can_start(&held)
                && let Some(job) = held.schedule.start()
            {
                self.staff(&mut held);
                return Some(job);
            }
            // More came while others waited on something outside the daemon.
            if held.stopping || held.idle >= held.schedule.most_running() {
                held.threads -= 1;
                return None;
            }
            held.idle += 1;
            held = poison::recover(self.work.wait(held), POOL);
            held.idle -= 1;
        }
    }

    fn run(self: &Arc<Self>, job: Job<StateId, Resting, Piece>) {
        let Job { id, state, work: Piece { work, counted }, dropped } = job;
        let Resting { seat, due_queued, .. } = state;
        let due_queued = due_queued && !work.is_due();
        counted.here();
        RUNS.set(Some((Arc::clone(self), id)));
        // A panic in the making is told by whoever asked for the state.
        let made = std::panic::catch_unwind(AssertUnwindSafe(|| seat.made())).ok().flatten();
        let Some(mut instance) = made else {
            RUNS.set(None);
            return self.let_go(id, None);
        };
        // A panic stops the plugin it happened in. The hook has logged it.
        if std::panic::catch_unwind(AssertUnwindSafe(|| instance.perform(work))).is_err() {
            instance.panicked();
        }
        if dropped > 0 {
            instance.lost(dropped);
        }
        RUNS.set(None);
        if instance.is_over() {
            instance.end_pane();
            return self.let_go(id, Some(instance));
        }

        let (dues, left_something) = (instance.dues(), instance.left_something());
        let due_ns = self.due_ns(dues);
        let (removed, is_sooner) = {
            let mut held = self.held();
            let removed = held
                .schedule
                .rest(id, Resting { seat: Seat::Made(Box::new(instance)), dues, due_queued });
            let is_sooner = removed.is_none()
                && due_ns
                    .is_some_and(|due| held.told_due_ns.is_none_or(|told| due + SOONER_NS < told))
                && !due_queued;
            self.rest.notify_all();
            self.staff(&mut held);
            (removed, is_sooner)
        };
        // Outside the lock: dropping a state runs what Lua frees.
        drop(removed);
        if left_something || is_sooner {
            (self.wake)();
        }
        // Last, so that whoever waits for the work to be done finds the wake counted.
        drop(counted);
    }

    /// Forgets a state that has ended by itself, with what waited for it.
    fn let_go(self: &Arc<Self>, id: StateId, instance: Option<Instance>) {
        let removed = {
            let mut held = self.held();
            let removed = held.schedule.remove(id);
            self.rest.notify_all();
            self.staff(&mut held);
            removed
        };
        // Outside the lock: dropping a state runs what Lua frees.
        drop((removed, instance));
        // It may have left something for the runtime, and nobody else would say so.
        (self.wake)();
    }
}

impl Pool {
    /// Waits until `done`, at most until `deadline`.
    fn wait_for<'a>(
        &'a self,
        mut held: MutexGuard<'a, Held>,
        deadline: Instant,
        done: impl Fn(&Held) -> bool,
    ) -> MutexGuard<'a, Held> {
        while !done(&held) {
            let left = deadline.saturating_duration_since(clock::machine_now());
            if left.is_zero() {
                break;
            }
            held = poison::recover(self.0.rest.wait_timeout(held, left), POOL).0;
        }
        held
    }

    /// The state at rest that was due first, or is due next, and when.
    fn soonest(&self, held: &Held) -> Option<(StateId, i128)> {
        let due = held.schedule.at_rest();
        due.filter(|(_, resting)| !resting.due_queued)
            .filter_map(|(id, resting)| Some((id, self.0.due_ns(resting.dues)?)))
            .min_by_key(|(_, due_ns)| *due_ns)
    }

    fn now_ns(&self) -> i128 {
        i128::try_from(self.0.clock.monotonic().as_nanos()).unwrap_or(i128::MAX)
    }

    fn queue(&self, held: &mut Held, id: StateId, lane: Lane, work: Work) {
        let may_drop = work.may_drop();
        held.schedule.post(id, lane, Piece { work, counted: settle::task() }, may_drop);
        self.0.staff(held);
    }
}

impl Crew for Pool {
    fn add(&self, id: StateId, seat: Seat) {
        let dues = seat.instance().map(Instance::dues).unwrap_or_default();
        self.0.held().schedule.add(id, Resting { seat, dues, due_queued: false });
    }

    fn post(&self, id: StateId, lane: Lane, work: Work) {
        self.queue(&mut self.0.held(), id, lane, work);
    }

    fn hold(&self, id: StateId) {
        self.0.held().schedule.hold(id);
    }

    fn take(&self, id: StateId, within: Duration) -> Taken {
        let mut held = self.0.held();
        held.schedule.hold(id);
        let deadline = clock::machine_now() + within;
        let mut held = self.wait_for(held, deadline, |held| held.schedule.is_at_rest(id));
        let (removed, events) = held.schedule.remove(id);
        let instance = match removed {
            Removed::AtRest(Resting { seat: Seat::Made(instance), .. }) => Some(*instance),
            Removed::AtRest(_) | Removed::Unknown => None,
            Removed::Running => {
                // Its place is free.
                self.0.staff(&mut held);
                None
            }
        };
        Taken { instance, events: events.into_iter().map(|piece| piece.work).collect() }
    }

    fn next_due_ns(&self) -> Option<i128> {
        let mut held = self.0.held();
        held.told_due_ns = self.soonest(&held).map(|(_, due_ns)| due_ns);
        Some(held.told_due_ns? - self.now_ns())
    }

    /// Queued behind what waits for the state already, so that a timer that came due while its
    /// plugin was busy does not overtake what happened before it.
    fn run_due(&self) {
        let mut held = self.0.held();
        let Some((id, due_ns)) = self.soonest(&held) else { return };
        if due_ns > self.now_ns() {
            return;
        }
        if let Some((_, resting)) = held.schedule.at_rest_mut().find(|(each, _)| *each == id) {
            resting.due_queued = true;
        }
        self.queue(&mut held, id, Lane::Event, Work::due());
    }

    fn pause(&self, within: Duration) -> Vec<StateId> {
        let mut held = self.0.held();
        held.pausing = true;
        self.0.staff(&mut held);
        let deadline = clock::machine_now() + within;
        let mut held = self.wait_for(held, deadline, |held| held.schedule.unfinished().is_empty());
        held.schedule.set_paused(true);
        held.schedule.unfinished()
    }

    fn each_at_rest(&self, visit: &mut dyn FnMut(StateId, &mut Instance)) {
        for (id, resting) in self.0.held().schedule.at_rest_mut() {
            if let Some(instance) = resting.seat.instance_mut() {
                visit(id, instance);
                resting.dues = instance.dues();
            }
        }
    }

    fn resume(&self) {
        let mut held = self.0.held();
        held.schedule.set_paused(false);
        held.pausing = false;
        self.0.staff(&mut held);
    }
}

impl Drop for Pool {
    /// Ends the threads that wait. One stuck in a call ends with the daemon.
    fn drop(&mut self) {
        let mut held = self.0.held();
        held.stopping = true;
        let schedule = std::mem::replace(&mut held.schedule, Schedule::new(0));
        self.0.work.notify_all();
        drop(held);
        drop(schedule);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::mpsc;

    use zeno_lua::host::SystemClock;

    use super::*;

    const WITHIN: Duration = Duration::from_secs(20);

    fn pool() -> Pool {
        Pool::new(2, None, Arc::new(SystemClock::new()), || {}, || true)
    }

    /// A state that tells `told` once it is asked for, and then waits aside until `on` is met.
    fn waiting(told: mpsc::Sender<&'static str>, name: &'static str, on: Arc<Barrier>) -> Seat {
        Seat::ToMake(Box::new(move || {
            told.send(name).unwrap();
            aside(|| on.wait());
            None
        }))
    }

    #[test]
    fn states_that_wait_while_they_are_made_hold_up_neither_whoever_adds_them_nor_another() {
        let pool = pool();
        let (told, heard) = mpsc::channel();
        let on = Arc::new(Barrier::new(4));
        for (number, name) in (1..).zip(["one", "two", "three"]) {
            pool.add(StateId::for_test(number), waiting(told.clone(), name, Arc::clone(&on)));
        }
        assert!(heard.try_recv().is_err(), "made with no work for it");
        for number in 1..=3 {
            pool.post(StateId::for_test(number), Lane::Event, Work::due());
        }

        // More than there are places, and none has gone on.
        let mut asked: Vec<_> = (0..3).map(|_| heard.recv_timeout(WITHIN).unwrap()).collect();
        asked.sort_unstable();
        assert_eq!(asked, ["one", "three", "two"]);
        on.wait();
        assert!(pool.pause(WITHIN).is_empty(), "a state that could not be made is let go of");
    }

    #[test]
    fn a_state_whose_making_panics_is_let_go_of() {
        let pool = pool();
        let id = StateId::for_test(1);
        pool.add(id, Seat::ToMake(Box::new(|| std::panic::resume_unwind(Box::new("made badly")))));
        pool.post(id, Lane::Event, Work::due());
        pool.post(id, Lane::Event, Work::due());
        assert!(pool.pause(WITHIN).is_empty());
        assert!(pool.0.held().schedule.at_rest().next().is_none());
    }
}
