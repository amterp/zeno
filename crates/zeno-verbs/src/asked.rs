//! The binding: what the daemon that was asked keeps for each use of an operation's name, and
//! section 4.4's seven rules for it.
//!
//! Every function that changes a binding returns a [`Change`]: the uses to write, and what to do
//! once they are written. Rule 1 is the caller's to keep. It writes each use named in
//! [`Change::touched`] before it carries out any of [`Change::effects`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::HOUR_MS;
use crate::rules::Rules;
use crate::words::{Ending, Reason, UseId, Verb};

/// A try's deadline when its call names none.
pub const GIVE_UP_AFTER_MS: u64 = 10 * 60 * 1000;
/// How long a binding is kept after its last try ended.
pub const KEPT_AFTER_ENDING_MS: u64 = 24 * HOUR_MS;
/// While an answer is owed, how far past the first owed try's deadline a later try's can be.
pub const OWED_FOR_MS: u64 = 24 * HOUR_MS;

/// Who an operation's name belongs to. A daemon keeps the bindings of the callers that asked
/// it, so the daemon is no part of this.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Caller {
    /// A plugin: its name, and where it came from.
    Plugin { name: String, source: String },
    /// A program, by the name its `Hello` gave.
    Program { name: String },
}

/// What a name is bound to. A call under the name for other work is `operation_reused`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub verb: Verb,
    /// What the verb is aimed at: a pane for a pane verb, the group, the participants and the
    /// recipients for a post, the group and the member for a ring.
    pub target: String,
}

/// How a binding's current try stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Unsent,
    Sent,
    /// The caller cancelled it. Only the cancel is sent from here on, and a try not sent by now
    /// never is.
    CancelWanted,
    Ended(Ending),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub caller: Caller,
    pub operation: String,
    pub work: Work,
    /// The daemon that acts, which every try and cancel of the use goes to.
    pub acting: String,
    pub use_id: UseId,
    pub try_number: u32,
    /// The number the caller knows the current try by.
    pub submission: u64,
    pub deadline_at_ms: u64,
    pub standing: Standing,
    /// The deadline of the first try the daemon that acts owes an answer for, while it owes
    /// one: from the moment a try of the use is sent until that daemon says how the use stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed_since_deadline_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    /// The caller forgot the name, so it no longer leads here. The binding is kept until its
    /// try ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forgotten: bool,
}

impl Binding {
    pub fn in_flight(&self) -> bool {
        !matches!(self.standing, Standing::Ended(_))
    }

    pub fn ending(&self) -> Option<&Ending> {
        match &self.standing {
            Standing::Ended(ending) => Some(ending),
            _ => None,
        }
    }

    pub fn owed(&self) -> bool {
        self.owed_since_deadline_at_ms.is_some()
    }

    /// Rule 7: an unsent try is this daemon's to end only while the daemon that acts owes no
    /// answer under the use, since work from an earlier try may still be queued there.
    fn ends_here(&self, rules: Rules) -> bool {
        self.standing == Standing::Unsent && !(rules.owed_rule && self.owed())
    }

    fn told(&self, ending: Ending) -> Effect {
        Effect::Tell {
            caller: self.caller.clone(),
            operation: self.operation.clone(),
            use_id: self.use_id.clone(),
            submission: self.submission,
            try_number: self.try_number,
            ending,
        }
    }

    fn try_sent(&self) -> Effect {
        Effect::SendTry {
            acting: self.acting.clone(),
            use_id: self.use_id.clone(),
            try_number: self.try_number,
            deadline_at_ms: self.deadline_at_ms,
        }
    }

    fn cancel_sent(&self) -> Effect {
        Effect::SendCancel {
            acting: self.acting.clone(),
            use_id: self.use_id.clone(),
            try_number: self.try_number,
            deadline_at_ms: self.deadline_at_ms,
        }
    }
}

/// A step to take once the bindings a change touched are written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    SendTry {
        acting: String,
        use_id: UseId,
        try_number: u32,
        deadline_at_ms: u64,
    },
    SendCancel {
        acting: String,
        use_id: UseId,
        try_number: u32,
        deadline_at_ms: u64,
    },
    /// Tell the caller how this try ended.
    Tell {
        caller: Caller,
        operation: String,
        use_id: UseId,
        submission: u64,
        try_number: u32,
        ending: Ending,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Uses whose binding changed. One that [`Bindings::get`] no longer finds was dropped.
    pub touched: Vec<UseId>,
    pub effects: Vec<Effect>,
}

/// A call of a verb under an operation's name.
#[derive(Clone, Debug)]
pub struct Call {
    pub caller: Caller,
    pub operation: String,
    pub work: Work,
    pub acting: String,
    pub give_up_after_ms: u64,
    /// The id of the use this call begins, if it begins one. No other use has it.
    pub fresh: UseId,
}

/// What a call came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Called {
    /// The name is bound to other work.
    Reused,
    /// A try is in flight, and nothing is sent.
    InFlight { use_id: UseId, submission: u64 },
    /// The use acted or may have, so the call is answered from the binding and nothing is sent.
    Answered { use_id: UseId, submission: u64, ending: Ending },
    /// A try began. [`Bindings::send`] sends it.
    Began { use_id: UseId, submission: u64, try_number: u32, deadline_at_ms: u64 },
}

impl Called {
    /// The refusal of the call itself, which begins no try.
    pub fn refusal(&self) -> Option<Reason> {
        matches!(self, Called::Reused).then_some(Reason::OperationReused)
    }
}

/// What a call under a name will do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// It is refused or answered from the binding, and no daemon is sent anything.
    Answer(Called),
    /// It begins the use's next try, which goes to the daemon the use is bound to.
    Try { use_id: UseId, acting: String },
    /// It begins a use.
    Use,
}

#[derive(Clone, Debug)]
pub struct Bindings {
    rules: Rules,
    uses: BTreeMap<UseId, Binding>,
    names: BTreeMap<(Caller, String), UseId>,
    next_submission: u64,
}

impl Bindings {
    pub fn new(rules: Rules) -> Bindings {
        Bindings { rules, uses: BTreeMap::new(), names: BTreeMap::new(), next_submission: 1 }
    }

    /// The bindings a daemon kept, as it starts again. `next_submission` is a number above every
    /// one it has given out.
    pub fn restored(
        rules: Rules,
        kept: impl IntoIterator<Item = Binding>,
        next_submission: u64,
    ) -> Bindings {
        let mut bindings = Bindings::new(rules);
        for binding in kept {
            bindings.next_submission = bindings.next_submission.max(binding.submission + 1);
            if !binding.forgotten {
                let name = (binding.caller.clone(), binding.operation.clone());
                bindings.names.insert(name, binding.use_id.clone());
            }
            bindings.uses.insert(binding.use_id.clone(), binding);
        }
        bindings.next_submission = bindings.next_submission.max(next_submission);
        bindings
    }

    pub fn get(&self, use_id: &UseId) -> Option<&Binding> {
        self.uses.get(use_id)
    }

    /// The binding a name leads to.
    pub fn named(&self, caller: &Caller, operation: &str) -> Option<&Binding> {
        let use_id = self.names.get(&(caller.clone(), operation.to_string()))?;
        self.uses.get(use_id)
    }

    /// Rules 2 and 5. A call under a name that is free begins a use. Under a bound name it is
    /// answered from the binding while a try is in flight or after an ending that says the use
    /// acted or may have, and otherwise begins the use's next try.
    pub fn next(&self, caller: &Caller, operation: &str, work: &Work, now_ms: u64) -> Next {
        let bound = self.named(caller, operation).filter(|binding| !expired(binding, now_ms));
        let Some(binding) = bound else { return Next::Use };
        let (use_id, submission) = (binding.use_id.clone(), binding.submission);
        if binding.work != *work {
            return Next::Answer(Called::Reused);
        }
        let Standing::Ended(ending) = &binding.standing else {
            return Next::Answer(Called::InFlight { use_id, submission });
        };
        if ending.is_last() {
            let ending = ending.clone().again();
            return Next::Answer(Called::Answered { use_id, submission, ending });
        }
        if self.tries_end_at_ms(binding).is_some_and(|end| now_ms >= end) {
            return Next::Use;
        }
        Next::Try { use_id, acting: binding.acting.clone() }
    }

    /// While an answer is owed, a later try's deadline stays within a day of the first owed
    /// try's, so the daemon that acts never forgets a use it is still sent tries under. Past that
    /// day the use is over.
    fn tries_end_at_ms(&self, binding: &Binding) -> Option<u64> {
        let first = binding.owed_since_deadline_at_ms.filter(|_| self.rules.retire_first)?;
        Some(first.saturating_add(OWED_FOR_MS))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Binding> {
        self.uses.values()
    }

    pub fn next_submission(&self) -> u64 {
        self.next_submission
    }

    /// Does what [`Bindings::next`] says of the call, whose own deadline a try gets.
    pub fn call(&mut self, call: Call, now_ms: u64) -> (Called, Change) {
        let mut change = Change::default();
        let deadline_at_ms = now_ms.saturating_add(call.give_up_after_ms);
        match self.next(&call.caller, &call.operation, &call.work, now_ms) {
            Next::Answer(called) => return (called, change),
            Next::Try { use_id, .. } => {
                let latest = self.uses.get(&use_id).and_then(|held| self.tries_end_at_ms(held));
                let binding = self.uses.get_mut(&use_id).expect("the binding just read");
                binding.try_number += 1;
                binding.submission = self.next_submission;
                binding.deadline_at_ms = latest.map_or(deadline_at_ms, |l| l.min(deadline_at_ms));
                binding.standing = Standing::Unsent;
                binding.ended_at_ms = None;
                self.next_submission += 1;
                change.touched.push(use_id.clone());
                let called = Called::Began {
                    use_id,
                    submission: binding.submission,
                    try_number: binding.try_number,
                    deadline_at_ms: binding.deadline_at_ms,
                };
                return (called, change);
            }
            Next::Use => {}
        }
        let name = (call.caller.clone(), call.operation.clone());
        if let Some(over) = self.names.remove(&name) {
            self.uses.remove(&over);
            change.touched.push(over);
        }

        let binding = Binding {
            caller: call.caller,
            operation: call.operation,
            work: call.work,
            acting: call.acting,
            use_id: call.fresh.clone(),
            try_number: 1,
            submission: self.next_submission,
            deadline_at_ms,
            standing: Standing::Unsent,
            owed_since_deadline_at_ms: None,
            ended_at_ms: None,
            forgotten: false,
        };
        self.next_submission += 1;
        let called = Called::Began {
            use_id: binding.use_id.clone(),
            submission: binding.submission,
            try_number: 1,
            deadline_at_ms,
        };
        self.names.insert(name, binding.use_id.clone());
        change.touched.push(binding.use_id.clone());
        self.uses.insert(binding.use_id.clone(), binding);
        (called, change)
    }

    /// Rule 3. Sends what a use has in flight: a try not yet sent, which is then owed an answer,
    /// a try sent before, under the same number and deadline, or only its cancel once the caller
    /// has cancelled it.
    pub fn send(&mut self, use_id: &UseId) -> Change {
        let mut change = Change::default();
        let Some(binding) = self.uses.get_mut(use_id) else { return change };
        match binding.standing {
            Standing::Unsent => {
                binding.standing = Standing::Sent;
                binding.owed_since_deadline_at_ms.get_or_insert(binding.deadline_at_ms);
                change.touched.push(use_id.clone());
                change.effects.push(binding.try_sent());
            }
            Standing::Sent => change.effects.push(binding.try_sent()),
            Standing::CancelWanted => change.effects.push(binding.cancel_sent()),
            Standing::Ended(_) => {}
        }
        change
    }

    /// [`Self::send`], after every earlier try for the same daemon that has not left yet: a call
    /// made just as a link returns would otherwise pass the ones that waited for it.
    pub fn send_in_order(&mut self, use_id: &UseId) -> Change {
        let Some(this) = self.uses.get(use_id) else { return Change::default() };
        let mut waiting: Vec<(u64, UseId)> = self
            .uses
            .values()
            .filter(|earlier| {
                earlier.acting == this.acting
                    && earlier.submission < this.submission
                    && earlier.standing == Standing::Unsent
            })
            .map(|earlier| (earlier.submission, earlier.use_id.clone()))
            .collect();
        waiting.sort_unstable();
        let mut change = Change::default();
        for earlier in waiting.iter().map(|(_, earlier)| earlier).chain([use_id]) {
            let sent = self.send(earlier);
            change.touched.extend(sent.touched);
            change.effects.extend(sent.effects);
        }
        change
    }

    /// A try marked sent never left this daemon, and never will. It stands unsent again, and the
    /// daemon that acts owes no answer unless an earlier try was sent.
    pub fn never_left(&mut self, use_id: &UseId, try_number: u32) {
        let Some(binding) = self.uses.get_mut(use_id) else { return };
        if binding.standing != Standing::Sent || binding.try_number != try_number {
            return;
        }
        binding.standing = Standing::Unsent;
        if binding.owed_since_deadline_at_ms == Some(binding.deadline_at_ms) {
            binding.owed_since_deadline_at_ms = None;
        }
    }

    /// A link to `acting` returned: everything in flight for that daemon is sent again, in the
    /// order it was submitted, since one line or key typed into a pane can depend on the last.
    pub fn link_returned(&mut self, acting: &str) -> Change {
        let mut bound: Vec<(u64, UseId)> = self
            .uses
            .values()
            .filter(|binding| binding.acting == acting && binding.in_flight())
            .map(|binding| (binding.submission, binding.use_id.clone()))
            .collect();
        bound.sort_unstable();
        let mut change = Change::default();
        for (_, use_id) in bound {
            let sent = self.send(&use_id);
            change.touched.extend(sent.touched);
            change.effects.extend(sent.effects);
        }
        change
    }

    /// The caller takes back what the use has queued. Rules 6 and 7 say when that ends the try
    /// here. Otherwise the daemon that acts decides, and the try stays in flight until it does.
    pub fn cancel(&mut self, caller: &Caller, operation: &str, now_ms: u64) -> Change {
        let Some(use_id) = self.names.get(&(caller.clone(), operation.to_string())).cloned() else {
            return Change::default();
        };
        self.cancel_use(&use_id, now_ms)
    }

    /// Cancels `use_id` only if its binding is still on `try_number`, so a cancel queued before a
    /// try ended and another began cannot withdraw the later try.
    pub fn cancel_try(&mut self, use_id: &UseId, try_number: u32, now_ms: u64) -> Change {
        if self.uses.get(use_id).is_none_or(|binding| binding.try_number != try_number) {
            return Change::default();
        }
        self.cancel_use(use_id, now_ms)
    }

    fn cancel_use(&mut self, use_id: &UseId, now_ms: u64) -> Change {
        let rules = self.rules;
        let mut change = Change::default();
        let Some(binding) = self.uses.get_mut(use_id) else { return change };
        match binding.standing {
            Standing::Unsent | Standing::Sent => {
                let was_sent = binding.standing == Standing::Sent;
                if binding.ends_here(rules) || (was_sent && !rules.cancel_waits) {
                    binding.standing = Standing::Ended(Ending::cancelled());
                    binding.ended_at_ms = Some(now_ms);
                    change.effects.push(binding.told(Ending::cancelled()));
                } else {
                    binding.standing = Standing::CancelWanted;
                }
                if was_sent || binding.standing == Standing::CancelWanted {
                    change.effects.push(binding.cancel_sent());
                }
                change.touched.push(use_id.clone());
            }
            // The try ended `no_answer` and the daemon that acts may still hold its work
            // queued, so a cancel goes out under that try's number. Nothing here changes.
            Standing::Ended(_) if binding.owed() => change.effects.push(binding.cancel_sent()),
            Standing::CancelWanted | Standing::Ended(_) => {}
        }
        self.drop_if_over(use_id);
        change
    }

    /// The caller ends its use of a name: a cancel, as above, and the name is free at once. The
    /// use keeps its binding until its try has ended.
    pub fn forget(&mut self, caller: &Caller, operation: &str, now_ms: u64) -> Change {
        let Some(use_id) = self.names.remove(&(caller.clone(), operation.to_string())) else {
            return Change::default();
        };
        let mut change = self.cancel_use(&use_id, now_ms);
        if let Some(binding) = self.uses.get_mut(&use_id) {
            binding.forgotten = true;
        }
        self.drop_if_over(&use_id);
        if !change.touched.contains(&use_id) {
            change.touched.push(use_id);
        }
        change
    }

    /// Makes every use of `from`'s a use of `to`'s: a plugin kept under its name alone turned out
    /// to be this one. Where both have an operation of one name, the name leads to `from`'s, and
    /// `to`'s is forgotten.
    pub fn adopt(&mut self, from: &Caller, to: &Caller) -> Change {
        let mut change = Change::default();
        if from == to {
            return change;
        }
        let uses = self.uses.values().filter(|binding| binding.caller == *from);
        for use_id in uses.map(|binding| binding.use_id.clone()).collect::<Vec<_>>() {
            let binding = self.uses.get_mut(&use_id).expect("a use just listed");
            binding.caller = to.clone();
            change.touched.push(use_id.clone());
            let operation = binding.operation.clone();
            // A forgotten use keeps going until it ends, under no name.
            let name = (from.clone(), operation.clone());
            if self.names.get(&name) != Some(&use_id) {
                continue;
            }
            self.names.remove(&name);
            let Some(displaced) = self.names.insert((to.clone(), operation), use_id) else {
                continue;
            };
            if let Some(binding) = self.uses.get_mut(&displaced) {
                binding.forgotten = true;
            }
            self.drop_if_over(&displaced);
            change.touched.push(displaced);
        }
        change
    }

    /// Rule 4. An ending from the daemon that acts is taken only for the try this daemon is
    /// waiting on, and that daemon then owes nothing: its answer says how the whole use stands.
    pub fn heard(
        &mut self,
        use_id: &UseId,
        try_number: u32,
        ending: Ending,
        now_ms: u64,
    ) -> Change {
        let mut change = Change::default();
        let Some(binding) = self.uses.get_mut(use_id) else { return change };
        let waiting = matches!(binding.standing, Standing::Sent | Standing::CancelWanted);
        if !waiting || binding.try_number != try_number {
            return change;
        }
        binding.standing = Standing::Ended(ending.clone());
        binding.ended_at_ms = Some(now_ms);
        binding.owed_since_deadline_at_ms = None;
        change.effects.push(binding.told(ending));
        change.touched.push(use_id.clone());
        self.drop_if_over(use_id);
        change
    }

    /// Ends a try this daemon knows did nothing, sent or not: one a daemon bound and stopped
    /// before the try's work was recorded.
    pub fn ended_here(&mut self, use_id: &UseId, ending: Ending, now_ms: u64) -> Change {
        let mut change = Change::default();
        let Some(binding) = self.uses.get_mut(use_id).filter(|binding| binding.in_flight()) else {
            return change;
        };
        binding.standing = Standing::Ended(ending.clone());
        binding.ended_at_ms = Some(now_ms);
        change.effects.push(binding.told(ending));
        change.touched.push(use_id.clone());
        self.drop_if_over(use_id);
        change
    }

    /// As [`Bindings::ended_here`], for a try [`Bindings::send`] marked sent that then was not: no
    /// answer is owed for it. One owed for an earlier try still is.
    pub fn ended_unsent(&mut self, use_id: &UseId, ending: Ending, now_ms: u64) -> Change {
        if let Some(binding) = self.uses.get_mut(use_id)
            && binding.owed_since_deadline_at_ms == Some(binding.deadline_at_ms)
        {
            binding.owed_since_deadline_at_ms = None;
        }
        self.ended_here(use_id, ending, now_ms)
    }

    /// Rule 6. A try whose deadline has passed ends here: `gave_up` with `unreachable` when it
    /// was never sent and no answer is owed, and `unknown` with `no_answer` otherwise.
    pub fn deadlines(&mut self, now_ms: u64) -> Change {
        self.deadlines_unless(now_ms, |_| false)
    }

    /// As `deadlines`, leaving alone each due try `held` names. A daemon that acts on its own
    /// try holds it briefly, so that the work's own ending at the deadline, `not_ready` say, is
    /// the one the caller hears and not `no_answer`.
    pub fn deadlines_unless(&mut self, now_ms: u64, held: impl Fn(&Binding) -> bool) -> Change {
        let rules = self.rules;
        let mut change = Change::default();
        let due: Vec<UseId> = self
            .uses
            .values()
            .filter(|binding| binding.in_flight() && binding.deadline_at_ms <= now_ms)
            .filter(|binding| !held(binding))
            .map(|binding| binding.use_id.clone())
            .collect();
        for use_id in due {
            let binding = self.uses.get_mut(&use_id).expect("a use just listed");
            let ending = if binding.ends_here(rules) {
                Ending::gave_up(Reason::Unreachable)
            } else {
                Ending::unknown(Reason::NoAnswer)
            };
            binding.standing = Standing::Ended(ending.clone());
            binding.ended_at_ms = Some(now_ms);
            change.effects.push(binding.told(ending));
            change.touched.push(use_id.clone());
            self.drop_if_over(&use_id);
        }
        change
    }

    /// The earliest deadline of a try in flight.
    pub fn next_deadline_at_ms(&self) -> Option<u64> {
        let in_flight = self.uses.values().filter(|binding| binding.in_flight());
        in_flight.map(|binding| binding.deadline_at_ms).min()
    }

    /// Shifts the deadline of each in-flight try in `uses` that was not already due at `since_ms`
    /// forward by `by_ms`, capped at `OWED_FOR_MS` past `owed_since_deadline_at_ms` when an answer
    /// is owed. Used when pane restore finishes so restore time does not consume a restored try's
    /// budget before the daemon can act, without extending tries bound after restore began.
    pub fn shift_deadlines(&mut self, uses: &[UseId], since_ms: u64, by_ms: u64) -> Change {
        let mut change = Change::default();
        if by_ms == 0 {
            return change;
        }
        for use_id in uses {
            let Some(binding) = self.uses.get_mut(use_id) else { continue };
            if !binding.in_flight() || binding.deadline_at_ms <= since_ms {
                continue;
            }
            let shifted = binding.deadline_at_ms.saturating_add(by_ms);
            let cap = binding
                .owed_since_deadline_at_ms
                .filter(|_| self.rules.retire_first)
                .map(|first| first.saturating_add(OWED_FOR_MS));
            let next = cap.map_or(shifted, |cap| shifted.min(cap).max(binding.deadline_at_ms));
            if next != binding.deadline_at_ms {
                binding.deadline_at_ms = next;
                change.touched.push(binding.use_id.clone());
            }
        }
        change
    }

    /// Drops each binding whose last try ended a day ago, which frees its name.
    pub fn expire(&mut self, now_ms: u64) -> Change {
        let over: Vec<UseId> = self
            .uses
            .values()
            .filter(|binding| expired(binding, now_ms))
            .map(|binding| binding.use_id.clone())
            .collect();
        for use_id in &over {
            if let Some(binding) = self.uses.remove(use_id) {
                let name = (binding.caller, binding.operation);
                if self.names.get(&name) == Some(use_id) {
                    self.names.remove(&name);
                }
            }
        }
        Change { touched: over, effects: Vec::new() }
    }

    /// A use its caller forgot keeps its binding only until its try has ended.
    fn drop_if_over(&mut self, use_id: &UseId) {
        if self.uses.get(use_id).is_some_and(|binding| binding.forgotten && !binding.in_flight()) {
            self.uses.remove(use_id);
        }
    }
}

fn expired(binding: &Binding, now_ms: u64) -> bool {
    binding.ended_at_ms.is_some_and(|ended| now_ms >= ended.saturating_add(KEPT_AFTER_ENDING_MS))
}
