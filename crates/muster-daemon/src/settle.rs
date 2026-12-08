//! Telling when the daemon has done all it is going to at the time it is, so that a test that
//! moves the daemon's clock can wait for what that led to (`test_clock.rs`).
//!
//! The daemon's loops hand each other work: a pane's reader tells the publisher its agent went
//! idle, which wakes the doorbell, which types into a pane. [`settle`] visits the loops in the
//! order work flows between them, waiting at each until it has gone round and has nothing left to
//! do, and stops after two passes in which no work was handed on. What was waiting as a pass began,
//! the pass runs; what was handed on during it was counted, so another pass follows. One quiet pass
//! would be enough if every hand-off were counted. The second also runs one that was not.
//!
//! A loop busy with something outside the daemon - a program that does not read, a machine that
//! does not answer - is away, and is not waited for.
//!
//! A release build has none of this: the types below are empty there, and the calls do nothing.

#[cfg(debug_assertions)]
pub(crate) use counted::*;
#[cfg(not(debug_assertions))]
pub(crate) use uncounted::*;

#[cfg(debug_assertions)]
mod counted {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    use crate::clock;

    /// How often a loop being waited for is looked at.
    const LOOK: Duration = Duration::from_micros(200);

    #[derive(Debug)]
    pub(crate) struct Counts {
        handed_off: AtomicU64,
        /// Threads running that were each started for one piece of work, and are not away.
        tasks: AtomicUsize,
    }

    impl Counts {
        pub(super) const fn new() -> Counts {
            Counts { handed_off: AtomicU64::new(0), tasks: AtomicUsize::new(0) }
        }

        pub(super) fn handed_off(&self) {
            self.handed_off.fetch_add(1, SeqCst);
        }
    }

    pub(crate) static COUNTS: Counts = Counts::new();

    /// Counts work handed to another of the daemon's loops. Called before it is handed over.
    pub(crate) fn handed_off() {
        COUNTS.handed_off();
    }

    thread_local! {
        static HERE: RefCell<Option<Place>> = const { RefCell::new(None) };
    }

    /// What [`settle`] knows a thread as.
    #[derive(Debug, Clone)]
    enum Place {
        /// One of the daemon's loops, by the count of reasons not to wait for it.
        Loop(Arc<AtomicUsize>),
        Task,
    }

    /// A thread [`settle`] waits for, until it ends or fails to start.
    #[derive(Debug)]
    pub(crate) struct Entry(Place);

    impl Entry {
        /// Called on the thread itself, as it starts.
        pub(crate) fn here(&self) {
            HERE.set(Some(self.0.clone()));
        }
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            handed_off();
            match &self.0 {
                Place::Loop(away) => away.fetch_add(1, SeqCst),
                Place::Task => COUNTS.tasks.fetch_sub(1, SeqCst),
            };
        }
    }

    /// A thread about to be started for one piece of work.
    pub(crate) fn task() -> Entry {
        COUNTS.tasks.fetch_add(1, SeqCst);
        handed_off();
        Entry(Place::Task)
    }

    /// This thread waits for something outside the daemon until it is dropped.
    #[derive(Debug)]
    pub(crate) struct Away(Option<Place>);

    pub(crate) fn away() -> Away {
        let here = HERE.with_borrow(Clone::clone);
        match &here {
            Some(Place::Loop(away)) => {
                away.fetch_add(1, SeqCst);
            }
            Some(Place::Task) => {
                COUNTS.tasks.fetch_sub(1, SeqCst);
            }
            None => {}
        }
        Away(here)
    }

    impl Drop for Away {
        fn drop(&mut self) {
            match &self.0 {
                Some(Place::Loop(away)) => {
                    away.fetch_sub(1, SeqCst);
                }
                Some(Place::Task) => {
                    COUNTS.tasks.fetch_add(1, SeqCst);
                }
                None => return,
            }
            handed_off();
        }
    }

    /// One of the daemon's loops, as it and [`settle`] share it.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct Round(Arc<Rounds>);

    #[derive(Debug, Default)]
    struct Rounds {
        started: AtomicBool,
        asked: AtomicU64,
        done: AtomicU64,
        look: AtomicBool,
        away: Arc<AtomicUsize>,
    }

    impl Round {
        /// The loop's thread is about to be started.
        pub(crate) fn start(&self) -> Entry {
            self.0.started.store(true, SeqCst);
            Entry(Place::Loop(Arc::clone(&self.0.away)))
        }

        /// The loop is going round, and has yet to look for anything to do.
        pub(crate) fn begin(&self) -> u64 {
            self.0.asked.load(SeqCst)
        }

        /// The loop has done all it has to, since it began, until something wakes it.
        pub(crate) fn end(&self, begun: u64) {
            self.0.done.fetch_max(begun, SeqCst);
        }

        /// [`clock::nap`] for this loop: not at all if it was asked to go round since it began,
        /// since what would wake it may have gone by already.
        pub(crate) fn nap(&self, left: Duration) -> Duration {
            if self.is_wanted() { Duration::ZERO } else { clock::nap(left) }
        }

        /// Whether the loop has been asked to go round and has not yet.
        pub(crate) fn is_wanted(&self) -> bool {
            self.0.asked.load(SeqCst) > self.0.done.load(SeqCst)
        }

        /// Whether the loop is to look now, however soon after its last look.
        pub(crate) fn take_look(&self) -> bool {
            self.0.look.swap(false, SeqCst)
        }

        /// Asks the loop to go round. Whoever asks then wakes it.
        pub(crate) fn ask(&self, look: bool) -> u64 {
            // First, since the loop reads the two in the other order.
            if look {
                self.0.look.store(true, SeqCst);
            }
            self.0.asked.fetch_add(1, SeqCst) + 1
        }

        pub(crate) fn came_round(&self, asked: u64) -> bool {
            !self.0.started.load(SeqCst)
                || self.0.done.load(SeqCst) >= asked
                || self.0.away.load(SeqCst) > 0
        }
    }

    /// How much a pane's writer has yet to write.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct Unwritten(Arc<Waiting>);

    #[derive(Debug, Default)]
    struct Waiting {
        count: AtomicUsize,
        away: Arc<AtomicUsize>,
    }

    impl Unwritten {
        /// The writer's thread is about to be started.
        pub(crate) fn start(&self) -> Entry {
            Entry(Place::Loop(Arc::clone(&self.0.away)))
        }

        pub(crate) fn queued(&self) {
            self.0.count.fetch_add(1, SeqCst);
            handed_off();
        }

        /// What was queued first is taken, and written once this is dropped.
        pub(crate) fn taking(&self) -> Taken {
            Taken(Arc::clone(&self.0))
        }

        pub(crate) fn is_done(&self) -> bool {
            self.0.count.load(SeqCst) == 0 || self.0.away.load(SeqCst) > 0
        }
    }

    #[derive(Debug)]
    pub(crate) struct Taken(Arc<Waiting>);

    impl Drop for Taken {
        fn drop(&mut self) {
            self.0.count.fetch_sub(1, SeqCst);
        }
    }

    /// Whether what was visited has come round.
    pub(crate) type Came<'a> = Box<dyn Fn() -> bool + 'a>;

    /// One stop of a pass: a loop, or several of a kind visited together.
    pub(crate) struct Station<'a> {
        pub(crate) name: &'static str,
        /// Asks it to go round, looking at the time when told to.
        pub(crate) visit: Box<dyn Fn(bool) -> Came<'a> + 'a>,
    }

    /// Visits `stations` until two passes in a row hand nothing on. An error says what had not
    /// finished by `deadline`.
    pub(crate) fn settle(
        counts: &Counts,
        stations: &[Station<'_>],
        deadline: Instant,
    ) -> Result<(), String> {
        let mut look = true;
        let mut quiet = 0;
        while quiet < 2 {
            let before = counts.handed_off.load(SeqCst);
            for station in stations {
                let came = (station.visit)(look);
                wait_for(station.name, deadline, came)?;
            }
            wait_for("a thread started for one piece of work", deadline, || {
                counts.tasks.load(SeqCst) == 0
            })?;
            look = false;
            quiet = if counts.handed_off.load(SeqCst) == before { quiet + 1 } else { 0 };
            if quiet == 0 && clock::machine_now() >= deadline {
                return Err("work handed on at every pass".to_string());
            }
        }
        Ok(())
    }

    fn wait_for(what: &str, deadline: Instant, done: impl Fn() -> bool) -> Result<(), String> {
        while !done() {
            if clock::machine_now() >= deadline {
                return Err(what.to_string());
            }
            std::thread::sleep(LOOK);
        }
        Ok(())
    }
}

#[cfg(not(debug_assertions))]
#[allow(clippy::unused_self, reason = "each stands for a method a debug build has a body for")]
mod uncounted {
    use std::time::Duration;

    pub(crate) fn handed_off() {}

    #[derive(Debug)]
    pub(crate) struct Entry;

    impl Entry {
        pub(crate) fn here(&self) {}
    }

    pub(crate) fn task() -> Entry {
        Entry
    }

    #[derive(Debug)]
    pub(crate) struct Away;

    pub(crate) fn away() -> Away {
        Away
    }

    #[derive(Debug, Clone, Default)]
    pub(crate) struct Round(());

    impl Round {
        pub(crate) fn start(&self) -> Entry {
            Entry
        }

        pub(crate) fn begin(&self) -> u64 {
            0
        }

        pub(crate) fn end(&self, _begun: u64) {}

        pub(crate) fn nap(&self, left: Duration) -> Duration {
            left
        }

        pub(crate) fn is_wanted(&self) -> bool {
            false
        }

        pub(crate) fn take_look(&self) -> bool {
            false
        }
    }

    #[derive(Debug, Clone, Default)]
    pub(crate) struct Unwritten(());

    impl Unwritten {
        pub(crate) fn start(&self) -> Entry {
            Entry
        }

        pub(crate) fn queued(&self) {}

        pub(crate) fn taking(&self) -> Taken {
            Taken
        }
    }

    #[derive(Debug)]
    pub(crate) struct Taken;

    const _: () = assert!(size_of::<(Entry, Away, Round, Unwritten, Taken)>() == 0);
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Duration;

    use super::*;
    use crate::clock;

    enum Sent {
        Wake,
        Work,
    }

    /// One of the daemon's loops, in miniature: it does each piece of work it is sent.
    struct Loop {
        round: Round,
        sender: Sender<Sent>,
        worked: Arc<AtomicUsize>,
    }

    impl Loop {
        /// A loop doing `work`, which returns false to end it.
        fn doing(work: impl Fn() -> bool + Send + 'static) -> Loop {
            let (sender, receiver) = mpsc::channel();
            let (round, worked) = (Round::default(), Arc::new(AtomicUsize::new(0)));
            let (entry, going, counted) = (round.start(), round.clone(), Arc::clone(&worked));
            std::thread::spawn(move || {
                entry.here();
                run(&receiver, &going, || {
                    let goes_on = work();
                    counted.fetch_add(1, SeqCst);
                    goes_on
                });
            });
            Loop { round, sender, worked }
        }

        /// A loop that hands each piece of work it does on to `next`.
        fn passing_to(next: &Loop, counts: Option<&Arc<Counts>>) -> Loop {
            let (next, counts) = (next.sender.clone(), counts.cloned());
            Loop::doing(move || {
                // Long enough that a settle which does not wait for it is over first.
                std::thread::sleep(Duration::from_millis(20));
                if let Some(counts) = &counts {
                    counts.handed_off();
                }
                next.send(Sent::Work).is_ok()
            })
        }

        fn give_work(&self) {
            self.sender.send(Sent::Work).unwrap();
        }

        fn worked(&self) -> usize {
            self.worked.load(SeqCst)
        }

        fn station(&self, name: &'static str) -> Station<'_> {
            Station {
                name,
                visit: Box::new(move |look| {
                    let asked = self.round.ask(look);
                    let _ = self.sender.send(Sent::Wake);
                    Box::new(move || self.round.came_round(asked))
                }),
            }
        }
    }

    fn run(receiver: &Receiver<Sent>, round: &Round, work: impl Fn() -> bool) {
        loop {
            let first = match receiver.recv_timeout(round.nap(PATIENCE)) {
                Ok(first) => Some(first),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let begun = round.begin();
            for sent in first.into_iter().chain(receiver.try_iter()) {
                if matches!(sent, Sent::Work) && !work() {
                    return;
                }
            }
            round.end(begun);
        }
    }

    fn settled(counts: &Counts, stations: &[Station<'_>], within: Duration) -> Result<(), String> {
        settle(counts, stations, clock::machine_now() + within)
    }

    const PATIENCE: Duration = Duration::from_secs(10);

    #[test]
    fn work_handed_back_up_the_order_is_waited_for() {
        let counts = Arc::new(Counts::new());
        let first = Loop::doing(|| true);
        let second = Loop::passing_to(&first, Some(&counts));
        let third = Loop::passing_to(&second, Some(&counts));
        third.give_work();
        let stations = [first.station("first"), second.station("second"), third.station("third")];
        settled(&counts, &stations, PATIENCE).unwrap();
        assert_eq!(first.worked(), 1);
    }

    #[test]
    fn work_whose_handing_on_nobody_counted_is_waited_for() {
        let counts = Arc::new(Counts::new());
        let first = Loop::doing(|| true);
        let second = Loop::passing_to(&first, None);
        let third = Loop::passing_to(&second, Some(&counts));
        third.give_work();
        let stations = [first.station("first"), second.station("second"), third.station("third")];
        settled(&counts, &stations, PATIENCE).unwrap();
        assert_eq!(first.worked(), 1);
    }

    #[test]
    fn a_loop_that_ends_while_it_is_waited_for_is_waited_for_no_longer() {
        let ending = Loop::doing(|| {
            std::thread::sleep(Duration::from_millis(20));
            false
        });
        ending.give_work();
        settled(&Counts::new(), &[ending.station("ending")], PATIENCE).unwrap();
    }

    #[test]
    fn a_loop_waiting_on_something_outside_is_not_waited_for_until_it_is_back() {
        let (answer, answers) = mpsc::channel::<()>();
        let calling = Loop::doing(move || {
            let _away = away();
            let _ = answers.recv();
            true
        });
        calling.give_work();
        let station = [calling.station("calling")];
        settled(&Counts::new(), &station, PATIENCE).unwrap();
        assert_eq!(calling.worked(), 0, "it is still waiting");

        answer.send(()).unwrap();
        let deadline = clock::machine_now() + PATIENCE;
        while calling.worked() == 0 && clock::machine_now() < deadline {
            settled(&Counts::new(), &station, PATIENCE).unwrap();
        }
        assert_eq!(calling.worked(), 1);
    }

    #[test]
    fn a_loop_not_started_is_not_waited_for() {
        let round = Round::default();
        assert!(round.came_round(round.ask(false)));
    }

    #[test]
    fn a_loop_that_does_not_come_round_is_named() {
        let (_kept, never) = mpsc::channel::<()>();
        let stuck = Loop::doing(move || never.recv().is_ok());
        stuck.give_work();
        let stations = [stuck.station("the stuck one")];
        let error = settled(&Counts::new(), &stations, Duration::from_millis(50)).unwrap_err();
        assert_eq!(error, "the stuck one");
    }

    #[test]
    fn work_that_never_ends_is_said_to() {
        let counts = Arc::new(Counts::new());
        let busy = Loop::doing(|| true);
        let handing_on = Station {
            name: "handing on",
            visit: Box::new(|_| {
                counts.handed_off();
                Box::new(|| true)
            }),
        };
        let stations = [busy.station("busy"), handing_on];
        let error = settled(&counts, &stations, Duration::from_millis(50)).unwrap_err();
        assert_eq!(error, "work handed on at every pass");
    }
}
