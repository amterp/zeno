//! Which Lua state runs next.
//!
//! Plain data with no thread in it, so that a test can play any order through it.
//! [`super::pool`] gives it threads.
//!
//! What a pane may run at once, and its own queue of rows, keys and drops
//! (`docs/pane-types.md`, section 10), belong here too: the first is one more thing that decides
//! whether a state may start, and the second is [`Lane::Input`] with a limit of its own.

use std::collections::{BTreeMap, VecDeque};

use zeno_lua::crew::Lane;

/// How many events wait for one state. Past that new ones are dropped, and the state judges
/// everything again once it has caught up.
pub(super) const EVENTS_PER_STATE: usize = 4096;

/// The states of the pool, each `S`, and the work that waits for them, each `W`.
pub(super) struct Schedule<K, S, W> {
    states: BTreeMap<K, Entry<S, W>>,
    running: BTreeMap<K, Running>,
    /// How many states may run anything at once.
    places: usize,
    /// How many more may run input.
    input_places: usize,
    paused: bool,
    /// How many pieces of work were ever queued, which orders them by age.
    queued: u64,
    order: Order,
}

struct Entry<S, W> {
    /// None while it runs.
    at_rest: Option<S>,
    input: VecDeque<Queued<W>>,
    calls: VecDeque<Queued<W>>,
    events: VecDeque<Queued<W>>,
    /// Events dropped since the state was last told so.
    dropped: u64,
    /// It is to begin nothing more.
    leaving: bool,
}

struct Queued<W> {
    number: u64,
    work: W,
}

struct Running {
    on_input: bool,
    /// It waits, and gave its place to another.
    aside: bool,
}

/// How the next state is chosen of those that can start.
enum Order {
    Oldest,
    /// By chance, from this generator's state, to find what depends on the order.
    Seeded(u64),
}

/// A state with the one piece of work it is to do.
pub(super) struct Job<K, S, W> {
    pub(super) id: K,
    pub(super) state: S,
    pub(super) work: W,
    /// How many events were dropped, told once with the last of those that were not.
    pub(super) dropped: u64,
}

/// What was taken off the schedule.
pub(super) enum Removed<S> {
    AtRest(S),
    /// It runs, and nothing waits for it any more.
    Running,
    Unknown,
}

impl<S, W> Entry<S, W> {
    fn lane(&mut self, lane: Lane) -> &mut VecDeque<Queued<W>> {
        match lane {
            Lane::Input => &mut self.input,
            Lane::Call => &mut self.calls,
            Lane::Event => &mut self.events,
        }
    }

    /// The lane whose work goes first, and that work's number.
    fn first(&self) -> Option<(Lane, u64)> {
        [(Lane::Input, &self.input), (Lane::Call, &self.calls), (Lane::Event, &self.events)]
            .into_iter()
            .find_map(|(lane, queue)| Some((lane, queue.front()?.number)))
    }
}

impl<K: Copy + Ord, S, W> Schedule<K, S, W> {
    pub(super) fn new(places: usize) -> Self {
        Schedule {
            states: BTreeMap::new(),
            running: BTreeMap::new(),
            places,
            input_places: 1,
            paused: false,
            queued: 0,
            order: Order::Oldest,
        }
    }

    /// One state at a time, chosen by chance from `seed`.
    pub(super) fn seeded(seed: u64) -> Self {
        Schedule { input_places: 0, order: Order::Seeded(seed), ..Schedule::new(1) }
    }

    pub(super) fn set_places(&mut self, places: usize) {
        if matches!(self.order, Order::Oldest) {
            self.places = places;
        }
    }

    /// How many states run at once, save those that wait.
    pub(super) fn most_running(&self) -> usize {
        self.places + self.input_places
    }

    pub(super) fn add(&mut self, id: K, state: S) {
        self.states.insert(
            id,
            Entry {
                at_rest: Some(state),
                input: VecDeque::new(),
                calls: VecDeque::new(),
                events: VecDeque::new(),
                dropped: 0,
                leaving: false,
            },
        );
    }

    /// Queues `work`. `may_drop` says it is an event a state can do without once it is told to
    /// judge everything again.
    pub(super) fn post(&mut self, id: K, lane: Lane, work: W, may_drop: bool) {
        let Some(entry) = self.states.get_mut(&id) else { return };
        if may_drop && entry.lane(lane).len() >= EVENTS_PER_STATE {
            entry.dropped += 1;
            return;
        }
        self.queued += 1;
        entry.lane(lane).push_back(Queued { number: self.queued, work });
    }

    fn may_start(&self, on_input: bool) -> bool {
        let (mut all, mut others) = (0, 0);
        for running in self.running.values().filter(|running| !running.aside) {
            all += 1;
            others += usize::from(!running.on_input);
        }
        !self.paused && all < self.most_running() && (on_input || others < self.places)
    }

    /// The states that can start now, each with whether it would run input and how old that is.
    fn ready(&self) -> impl Iterator<Item = (K, Lane, u64)> + '_ {
        let (input, others) = (self.may_start(true), self.may_start(false));
        self.states.iter().filter_map(move |(id, entry)| {
            entry.at_rest.as_ref().filter(|_| !entry.leaving)?;
            let (lane, number) = entry.first()?;
            let may = if lane == Lane::Input { input } else { others };
            may.then_some((*id, lane, number))
        })
    }

    pub(super) fn can_start(&self) -> bool {
        self.ready().next().is_some()
    }

    /// Takes the state that runs next off its rest, with the work it is to do: input before
    /// anything else, and then what has waited longest.
    pub(super) fn start(&mut self) -> Option<Job<K, S, W>> {
        let (id, lane) = match self.order {
            Order::Oldest => {
                let first =
                    self.ready().min_by_key(|(_, lane, number)| (*lane != Lane::Input, *number));
                first.map(|(id, lane, _)| (id, lane))?
            }
            Order::Seeded(state) => {
                let ready: Vec<_> = self.ready().map(|(id, lane, _)| (id, lane)).collect();
                let (state, drawn) = splitmix64(state);
                self.order = Order::Seeded(state);
                let count = u64::try_from(ready.len()).ok().filter(|count| *count > 0)?;
                ready[usize::try_from(drawn % count).ok()?]
            }
        };
        let entry = self.states.get_mut(&id)?;
        let work = entry.lane(lane).pop_front()?.work;
        let state = entry.at_rest.take()?;
        let dropped = if entry.events.is_empty() { std::mem::take(&mut entry.dropped) } else { 0 };
        self.running.insert(id, Running { on_input: lane == Lane::Input, aside: false });
        Some(Job { id, state, work, dropped })
    }

    /// A state has done its work. Gives it back when it was taken off the schedule meanwhile.
    pub(super) fn rest(&mut self, id: K, state: S) -> Option<S> {
        if self.running.remove(&id).is_none() {
            return Some(state);
        }
        match self.states.get_mut(&id) {
            Some(entry) => {
                entry.at_rest = Some(state);
                None
            }
            None => Some(state),
        }
    }

    /// A running state begins or ends a wait. One that ends it goes on at once, so for a moment
    /// more may run than there are places, and nothing new starts until one is free.
    pub(super) fn set_aside(&mut self, id: K, aside: bool) {
        if let Some(running) = self.running.get_mut(&id) {
            running.aside = aside;
        }
    }

    /// Has a state begin nothing more, until it is removed.
    pub(super) fn hold(&mut self, id: K) {
        if let Some(entry) = self.states.get_mut(&id) {
            entry.leaving = true;
        }
    }

    /// Takes a state off the schedule, and gives back the events that waited for it. One that runs
    /// gives up its place now, whenever it ends.
    pub(super) fn remove(&mut self, id: K) -> (Removed<S>, Vec<W>) {
        let Some(entry) = self.states.remove(&id) else { return (Removed::Unknown, Vec::new()) };
        self.running.remove(&id);
        let events = entry.events.into_iter().map(|queued| queued.work).collect();
        (entry.at_rest.map_or(Removed::Running, Removed::AtRest), events)
    }

    pub(super) fn is_at_rest(&self, id: K) -> bool {
        self.states.get(&id).is_none_or(|entry| entry.at_rest.is_some())
    }

    pub(super) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// The states that run, or that work waits for.
    pub(super) fn unfinished(&self) -> Vec<K> {
        let unfinished = |entry: &Entry<S, W>| entry.at_rest.is_none() || entry.first().is_some();
        self.states.iter().filter(|(_, entry)| unfinished(entry)).map(|(id, _)| *id).collect()
    }

    /// The states at rest, whether or not work waits for them.
    pub(super) fn at_rest(&self) -> impl Iterator<Item = (K, &S)> + '_ {
        self.states.iter().filter_map(|(id, entry)| Some((*id, entry.at_rest.as_ref()?)))
    }

    pub(super) fn at_rest_mut(&mut self) -> impl Iterator<Item = (K, &mut S)> + '_ {
        self.states.iter_mut().filter_map(|(id, entry)| Some((*id, entry.at_rest.as_mut()?)))
    }
}

fn splitmix64(state: u64) -> (u64, u64) {
    let state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut drawn = state;
    drawn = (drawn ^ (drawn >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    drawn = (drawn ^ (drawn >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (state, drawn ^ (drawn >> 31))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Played = Schedule<u32, (), &'static str>;

    fn with(places: usize, states: &[u32]) -> Played {
        let mut schedule = Schedule::new(places);
        for id in states {
            schedule.add(*id, ());
        }
        schedule
    }

    /// Starts one state and ends its work at once.
    fn step(schedule: &mut Played) -> Option<(u32, &'static str)> {
        let job = schedule.start()?;
        assert!(schedule.rest(job.id, ()).is_none());
        Some((job.id, job.work))
    }

    fn started(schedule: &mut Played) -> Option<(u32, &'static str)> {
        schedule.start().map(|job| (job.id, job.work))
    }

    #[test]
    fn one_state_runs_its_input_then_its_calls_then_its_events_each_in_order() {
        let mut schedule = with(2, &[1]);
        schedule.post(1, Lane::Event, "event 1", true);
        schedule.post(1, Lane::Call, "call", false);
        schedule.post(1, Lane::Event, "event 2", true);
        schedule.post(1, Lane::Input, "input 1", false);
        schedule.post(1, Lane::Input, "input 2", false);

        let order: Vec<_> = std::iter::from_fn(|| step(&mut schedule)).map(|(_, w)| w).collect();
        assert_eq!(order, ["input 1", "input 2", "call", "event 1", "event 2"]);
    }

    #[test]
    fn a_state_does_one_thing_at_a_time_while_others_go_on() {
        let mut schedule = with(4, &[1, 2]);
        schedule.post(1, Lane::Event, "stuck", true);
        schedule.post(1, Lane::Event, "behind it", true);
        schedule.post(2, Lane::Event, "beside it", true);

        assert_eq!(started(&mut schedule), Some((1, "stuck")));
        assert_eq!(step(&mut schedule), Some((2, "beside it")));
        assert_eq!(started(&mut schedule), None);
        assert!(schedule.rest(1, ()).is_none());
        assert_eq!(started(&mut schedule), Some((1, "behind it")));
    }

    #[test]
    fn the_oldest_work_goes_first_unless_another_state_has_input() {
        let mut schedule = with(1, &[1, 2, 3]);
        schedule.post(3, Lane::Event, "first", true);
        schedule.post(1, Lane::Call, "second", false);
        schedule.post(2, Lane::Input, "typed", false);

        assert_eq!(step(&mut schedule), Some((2, "typed")));
        assert_eq!(step(&mut schedule), Some((3, "first")));
        assert_eq!(step(&mut schedule), Some((1, "second")));
    }

    #[test]
    fn one_place_is_kept_for_input_when_every_other_is_taken() {
        let mut schedule = with(2, &[1, 2, 3, 4, 5]);
        for id in [1, 2, 3] {
            schedule.post(id, Lane::Event, "event", true);
        }
        assert!(started(&mut schedule).is_some() && started(&mut schedule).is_some());
        assert_eq!(started(&mut schedule), None);

        schedule.post(4, Lane::Input, "typed", false);
        schedule.post(5, Lane::Input, "typed later", false);
        assert_eq!(started(&mut schedule), Some((4, "typed")));
        assert_eq!(started(&mut schedule), None, "the place for input holds one");

        // The one that ends leaves a place any work may take, although input still runs.
        assert!(schedule.rest(1, ()).is_none());
        assert_eq!(started(&mut schedule), Some((5, "typed later")));
        assert!(schedule.rest(5, ()).is_none());
        assert_eq!(started(&mut schedule), Some((3, "event")));
    }

    #[test]
    fn a_change_of_places_holds_for_what_starts_next_and_stops_nothing() {
        let mut schedule = with(2, &[1, 2, 3]);
        for id in [1, 2, 3] {
            schedule.post(id, Lane::Event, "event", true);
        }
        assert!(started(&mut schedule).is_some() && started(&mut schedule).is_some());
        schedule.set_places(1);
        assert!(schedule.rest(1, ()).is_none());
        assert_eq!(started(&mut schedule), None, "one still runs");
        schedule.set_places(2);
        assert_eq!(started(&mut schedule), Some((3, "event")));
    }

    #[test]
    fn a_state_that_waits_gives_its_place_to_another_until_it_goes_on() {
        let mut schedule = with(1, &[1, 2, 3]);
        for id in [1, 2, 3] {
            schedule.post(id, Lane::Event, "event", true);
        }
        assert_eq!(started(&mut schedule), Some((1, "event")));
        assert!(!schedule.can_start());
        schedule.set_aside(1, true);
        assert_eq!(started(&mut schedule), Some((2, "event")));

        // It goes on beside the one that took its place, and nothing new starts until both end.
        schedule.set_aside(1, false);
        assert!(schedule.rest(2, ()).is_none());
        assert!(!schedule.can_start());
        assert!(schedule.rest(1, ()).is_none());
        assert_eq!(started(&mut schedule), Some((3, "event")));
    }

    #[test]
    fn a_full_queue_drops_new_events_and_says_how_many_once_it_is_empty() {
        let mut schedule = with(1, &[1, 2]);
        for _ in 0..EVENTS_PER_STATE + 3 {
            schedule.post(1, Lane::Event, "event", true);
        }
        schedule.post(1, Lane::Event, "an ending", false);
        schedule.post(2, Lane::Event, "elsewhere", true);

        let mut told = Vec::new();
        while let Some(job) = schedule.start() {
            if job.dropped > 0 {
                told.push((job.id, job.work, job.dropped));
            }
            assert!(schedule.rest(job.id, ()).is_none());
        }
        assert_eq!(told, [(1, "an ending", 3)]);
    }

    #[test]
    fn a_state_that_is_to_go_begins_nothing_more_and_gives_back_its_events() {
        let mut schedule = with(1, &[1]);
        for event in ["runs", "first", "second"] {
            schedule.post(1, Lane::Event, event, true);
        }
        assert_eq!(started(&mut schedule), Some((1, "runs")));
        schedule.hold(1);
        assert!(schedule.rest(1, ()).is_none());
        assert_eq!(started(&mut schedule), None);
        assert!(
            matches!(schedule.remove(1), (Removed::AtRest(()), events) if events == ["first", "second"])
        );
    }

    #[test]
    fn a_state_removed_while_it_runs_frees_its_place_and_comes_back_to_nobody() {
        let mut schedule = with(1, &[1, 2]);
        schedule.post(1, Lane::Event, "stuck", true);
        schedule.post(1, Lane::Event, "never run", true);
        schedule.post(2, Lane::Event, "event", true);
        assert_eq!(started(&mut schedule), Some((1, "stuck")));

        assert!(
            matches!(schedule.remove(1), (Removed::Running, events) if events == ["never run"])
        );
        assert_eq!(step(&mut schedule), Some((2, "event")));
        schedule.set_aside(1, false);
        assert!(schedule.rest(1, ()).is_some());
        assert_eq!(started(&mut schedule), None);
        assert!(schedule.unfinished().is_empty());
    }

    #[test]
    fn nothing_starts_while_paused_and_what_waits_is_named() {
        let mut schedule = with(2, &[1, 2, 3]);
        schedule.post(1, Lane::Event, "running", true);
        assert!(started(&mut schedule).is_some());
        schedule.post(2, Lane::Input, "waiting", false);
        schedule.set_paused(true);

        assert_eq!(started(&mut schedule), None);
        assert_eq!(schedule.unfinished(), [1, 2]);
        schedule.set_paused(false);
        assert_eq!(started(&mut schedule), Some((2, "waiting")));
    }

    #[test]
    fn a_seed_gives_one_order_again_and_other_seeds_give_others() {
        let order = |seed| {
            let mut schedule: Played = Schedule::seeded(seed);
            for id in 0..8 {
                schedule.add(id, ());
                schedule.post(id, Lane::Event, "event", true);
            }
            std::iter::from_fn(|| step(&mut schedule)).map(|(id, _)| id).collect::<Vec<_>>()
        };
        assert_eq!(order(7), order(7));
        assert!((0..20).any(|seed| order(seed) != order(7)));
        let mut all = order(7);
        all.sort_unstable();
        assert_eq!(all, (0..8).collect::<Vec<_>>());
    }
}
