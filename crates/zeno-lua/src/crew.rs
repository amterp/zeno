//! Who runs the work of the Lua states.
//!
//! [`crate::runtime::Runtime`] decides what each state is to do and hands it to a crew. A crew
//! knows a state by its number and nothing of plugins, so a state of any kind can be given to it.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use zeno_core::diagnostics::poison;

use crate::instance::{Instance, Work};

/// One Lua state, for as long as the runtime that made it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StateId(pub(crate) u64);

impl StateId {
    #[doc(hidden)]
    pub fn for_test(number: u64) -> StateId {
        StateId(number)
    }

    pub fn number(self) -> u64 {
        self.0
    }
}

/// Which of a state's work goes first. Work in one lane is done in the order it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lane {
    /// What the person does and waits to see done.
    Input,
    /// Runs somebody asked for, and what lets one go on.
    Call,
    /// What happened in the workspace.
    Event,
}

/// A state, or what makes it once there is work for it. Making one takes a few milliseconds of a
/// thread, and code that does so with a lock held gives the making to the crew instead.
pub enum Seat {
    Made(Box<Instance>),
    /// Gives none when the state is not wanted any more or could not be made, which it has told
    /// whoever asked for it.
    ToMake(Box<dyn FnOnce() -> Option<Instance> + Send>),
}

impl Seat {
    /// The state, made now if it was not.
    pub fn made(self) -> Option<Instance> {
        match self {
            Seat::Made(instance) => Some(*instance),
            Seat::ToMake(make) => make(),
        }
    }

    pub fn instance(&self) -> Option<&Instance> {
        match self {
            Seat::Made(instance) => Some(instance),
            Seat::ToMake(_) => None,
        }
    }

    pub fn instance_mut(&mut self) -> Option<&mut Instance> {
        match self {
            Seat::Made(instance) => Some(instance),
            Seat::ToMake(_) => None,
        }
    }
}

impl std::fmt::Debug for Seat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Seat::Made(instance) => instance.fmt(formatter),
            Seat::ToMake(_) => formatter.write_str("ToMake"),
        }
    }
}

/// Any thread may reach a crew, and a state may while it runs: none of these waits for a state,
/// save [`Crew::take`] and [`Crew::pause`] for the time they are given.
///
/// A crew lets go of a state by itself once the state [is over](Instance::is_over).
pub trait Crew: Send + Sync {
    fn add(&self, id: StateId, seat: Seat);

    /// Has a state do `work`, now or later. Work for a state the crew does not have is dropped.
    fn post(&self, id: StateId, lane: Lane, work: Work);

    /// Has a state begin nothing more until it is taken.
    fn hold(&self, _id: StateId) {}

    /// Takes a state off the crew. It begins nothing more from this call on.
    fn take(&self, id: StateId, within: Duration) -> Taken;

    /// How long until [`Crew::run_due`] has something to run, as [`Instance::next_due_ns`] says
    /// it. None from a crew that runs timers by itself.
    fn next_due_ns(&self) -> Option<i128>;

    /// Runs the one timer or save that was due first, of all states.
    fn run_due(&self);

    /// Lets work that has begun or waits its turn end, `within` that time, and begins no more
    /// until [`Crew::resume`]. Names the states that still run then.
    fn pause(&self, within: Duration) -> Vec<StateId>;

    /// Visits every state that runs nothing, while paused.
    fn each_at_rest(&self, visit: &mut dyn FnMut(StateId, &mut Instance));

    fn resume(&self);
}

/// What [`Crew::take`] gives back.
#[derive(Debug, Default)]
pub struct Taken {
    /// None when what the state runs has not ended in the time given. The crew has let go of it.
    pub instance: Option<Instance>,
    /// The [`Lane::Event`] work it had not begun, oldest first.
    pub events: Vec<Work>,
}

/// Runs everything at once on the thread that asks, so that what a caller handed over is done
/// when the call returns. What a state hands over while it runs is done after that, before the
/// call that set it running returns.
#[derive(Debug, Default)]
pub struct Inline(Mutex<Seats>);

#[derive(Debug, Default)]
struct Seats {
    /// Each state, or none while it runs.
    states: Vec<(StateId, Option<Seat>)>,
    queued: Vec<(StateId, Lane, Work)>,
    running: bool,
}

impl Seats {
    fn seat(&mut self, id: StateId) -> Option<&mut Option<Seat>> {
        self.states.iter_mut().find(|(each, _)| *each == id).map(|(_, seat)| seat)
    }

    fn soonest(&self) -> Option<(StateId, i128)> {
        let due = self.states.iter();
        due.filter_map(|(id, seat)| Some((*id, seat.as_ref()?.instance()?.next_due_ns()?)))
            .min_by_key(|(_, wait_ns)| *wait_ns)
    }

    /// The queued work that goes first: by its lane, and then the oldest.
    fn next(&mut self) -> Option<(StateId, Work)> {
        let first = self.queued.iter().map(|(_, lane, _)| *lane).min()?;
        let at = self.queued.iter().position(|(_, lane, _)| *lane == first)?;
        let (id, _, work) = self.queued.remove(at);
        Some((id, work))
    }
}

impl Inline {
    fn seats(&self) -> MutexGuard<'_, Seats> {
        poison::lock(&self.0, "plugin.inline_crew")
    }

    /// Runs what `work` does with a state, and gives the state back unless it is over.
    fn run(&self, id: StateId, work: impl FnOnce(&mut Instance)) {
        let Some(seat) = self.seats().seat(id).and_then(Option::take) else { return };
        let kept = seat.made().and_then(|mut instance| {
            work(&mut instance);
            if instance.is_over() {
                instance.end_pane();
                return None;
            }
            Some(Seat::Made(Box::new(instance)))
        });
        let mut seats = self.seats();
        match (kept, seats.seat(id)) {
            (Some(kept), Some(seat)) => *seat = Some(kept),
            _ => seats.states.retain(|(each, _)| *each != id),
        }
    }

    fn run_queued(&self) {
        if std::mem::replace(&mut self.seats().running, true) {
            return;
        }
        let _stopped = Stopped(self);
        loop {
            let Some((id, work)) = self.seats().next() else { return };
            self.run(id, |instance| instance.perform(work));
        }
    }
}

struct Stopped<'a>(&'a Inline);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        self.0.seats().running = false;
    }
}

impl Crew for Inline {
    fn add(&self, id: StateId, seat: Seat) {
        self.seats().states.push((id, Some(seat)));
    }

    fn post(&self, id: StateId, lane: Lane, work: Work) {
        self.seats().queued.push((id, lane, work));
        self.run_queued();
    }

    fn take(&self, id: StateId, _within: Duration) -> Taken {
        let mut seats = self.seats();
        let at = seats.states.iter().position(|(each, _)| *each == id);
        let seat = at.and_then(|at| seats.states.remove(at).1);
        let instance = match seat {
            Some(Seat::Made(instance)) => Some(*instance),
            Some(Seat::ToMake(_)) | None => None,
        };
        Taken { instance, events: Vec::new() }
    }

    fn next_due_ns(&self) -> Option<i128> {
        self.seats().soonest().map(|(_, wait_ns)| wait_ns)
    }

    fn run_due(&self) {
        let soonest = self.seats().soonest();
        if let Some((id, _)) = soonest {
            // What it posts to itself waits until it is back in its seat.
            self.seats().running = true;
            {
                let _stopped = Stopped(self);
                self.run(id, Instance::run_due);
            }
            self.run_queued();
        }
    }

    fn pause(&self, _within: Duration) -> Vec<StateId> {
        Vec::new()
    }

    fn each_at_rest(&self, visit: &mut dyn FnMut(StateId, &mut Instance)) {
        for (id, seat) in &mut self.seats().states {
            if let Some(instance) = seat.as_mut().and_then(Seat::instance_mut) {
                visit(*id, instance);
            }
        }
    }

    fn resume(&self) {}
}
