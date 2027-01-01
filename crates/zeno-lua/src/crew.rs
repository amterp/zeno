//! Who runs the work of the Lua states.
//!
//! [`crate::runtime::Runtime`] decides what each state is to do and hands it to a crew. A crew
//! knows a state by its number and nothing of plugins, so a state of any kind can be given to it.

use std::time::Duration;

use crate::instance::{Instance, Work};

/// One Lua state, for as long as the runtime that made it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StateId(pub(crate) u64);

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

pub trait Crew: Send {
    fn add(&mut self, id: StateId, instance: Instance);

    /// Has a state do `work`, now or later. Work for a state the crew does not have is dropped.
    fn post(&mut self, id: StateId, lane: Lane, work: Work);

    /// Has a state begin nothing more until it is taken.
    fn hold(&mut self, _id: StateId) {}

    /// Takes a state off the crew. It begins nothing more from this call on.
    fn take(&mut self, id: StateId, within: Duration) -> Taken;

    /// How long until [`Crew::run_due`] has something to run, as [`Instance::next_due_ns`] says
    /// it. None from a crew that runs timers by itself.
    fn next_due_ns(&self) -> Option<i128>;

    /// Runs the one timer or save that was due first, of all states.
    fn run_due(&mut self);

    /// Lets work that has begun or waits its turn end, `within` that time, and begins no more
    /// until [`Crew::resume`]. Names the states that still run then.
    fn pause(&mut self, within: Duration) -> Vec<StateId>;

    /// Visits every state that runs nothing, while paused.
    fn each_at_rest(&mut self, visit: &mut dyn FnMut(StateId, &mut Instance));

    fn resume(&mut self);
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
/// when the call returns.
#[derive(Debug, Default)]
pub struct Inline(Vec<(StateId, Instance)>);

impl Inline {
    fn soonest(&self) -> Option<(usize, i128)> {
        let due = self.0.iter().enumerate();
        due.filter_map(|(at, (_, instance))| Some((at, instance.next_due_ns()?)))
            .min_by_key(|(_, wait_ns)| *wait_ns)
    }
}

impl Crew for Inline {
    fn add(&mut self, id: StateId, instance: Instance) {
        self.0.push((id, instance));
    }

    fn post(&mut self, id: StateId, _lane: Lane, work: Work) {
        if let Some((_, instance)) = self.0.iter_mut().find(|(each, _)| *each == id) {
            instance.perform(work);
        }
    }

    fn take(&mut self, id: StateId, _within: Duration) -> Taken {
        let at = self.0.iter().position(|(each, _)| *each == id);
        Taken { instance: at.map(|at| self.0.remove(at).1), events: Vec::new() }
    }

    fn next_due_ns(&self) -> Option<i128> {
        self.soonest().map(|(_, wait_ns)| wait_ns)
    }

    fn run_due(&mut self) {
        if let Some((at, _)) = self.soonest() {
            self.0[at].1.run_due();
        }
    }

    fn pause(&mut self, _within: Duration) -> Vec<StateId> {
        Vec::new()
    }

    fn each_at_rest(&mut self, visit: &mut dyn FnMut(StateId, &mut Instance)) {
        for (id, instance) in &mut self.0 {
            visit(*id, instance);
        }
    }

    fn resume(&mut self) {}
}
