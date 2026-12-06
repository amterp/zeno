//! One caller, one operation name, the daemon that was asked ("A") and the daemon that acts
//! ("B"), as `docs/models/verbs.qnt` has them, around the real binding and record code.
//!
//! A message once sent stays in `soup` and may be delivered at any time, any number of times, or
//! never. Each daemon has a disk, which is the JSON of what it keeps, and a restart reads it
//! back. The world also watches what the model's properties are about: what the caller heard,
//! and what B wrote to its pane.

use std::collections::BTreeMap;

use muster_verbs::acting::{self, Arrival, Cancelled, Record, Records, Tried};
use muster_verbs::asked::{Binding, Bindings, Call, Called, Caller, Change, Effect, Work};
use muster_verbs::{Ending, GuardWord, Reason, Rules, Step, UseId, Verb};

pub(crate) const MINUTE_MS: u64 = 60 * 1000;
pub(crate) const HOUR_MS: u64 = 60 * MINUTE_MS;
pub(crate) const OPERATION: &str = "threshold";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Msg {
    Try { use_id: UseId, try_number: u32, deadline_at_ms: u64 },
    Cancel { use_id: UseId, try_number: u32, deadline_at_ms: u64 },
    Ending { use_id: UseId, try_number: u32, ending: Ending },
}

/// The model's three switches for rules this crate does not decide.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Habits {
    /// A writes each binding before the step it covers. Without, its disk is one write behind.
    pub(crate) asked_writes_ahead: bool,
    /// B writes each record before the step it covers.
    pub(crate) acting_writes_ahead: bool,
    /// B checks `expect` again before it writes to the pane.
    pub(crate) check_before_write: bool,
}

impl Habits {
    pub(crate) const DESIGN: Habits =
        Habits { asked_writes_ahead: true, acting_writes_ahead: true, check_before_write: true };
}

#[derive(Debug)]
pub(crate) struct World {
    rules: Rules,
    habits: Habits,
    pub(crate) a: Bindings,
    a_disk: String,
    a_unwritten: Option<String>,
    pub(crate) b: Records,
    b_disk: String,
    b_unwritten: Option<String>,
    pub(crate) soup: Vec<Msg>,
    pub(crate) now_ms: u64,
    /// How far B's clock is ahead of A's.
    pub(crate) b_ahead_ms: i64,
    pub(crate) guard_holds: bool,

    minted: u32,
    epoch: u32,
    owner: BTreeMap<UseId, u32>,
    bound: Option<UseId>,
    lost_binding: bool,
    pub(crate) heard: Vec<(UseId, u32, Ending)>,
    began: BTreeMap<UseId, u32>,
    writes: BTreeMap<UseId, u32>,
    write_try: BTreeMap<UseId, u32>,
    then_writes: BTreeMap<UseId, u32>,
    wrote_unguarded: bool,
}

fn caller() -> Caller {
    Caller::Plugin { name: "compaction".into(), source: "built-in".into() }
}

impl World {
    pub(crate) fn new(rules: Rules, habits: Habits) -> World {
        World {
            rules,
            habits,
            a: Bindings::new(rules),
            a_disk: "[]".into(),
            a_unwritten: None,
            b: Records::new(rules),
            b_disk: "[]".into(),
            b_unwritten: None,
            soup: Vec::new(),
            now_ms: 1_000_000_000,
            b_ahead_ms: 0,
            guard_holds: true,
            minted: 0,
            epoch: 1,
            owner: BTreeMap::new(),
            bound: None,
            lost_binding: false,
            heard: Vec::new(),
            began: BTreeMap::new(),
            writes: BTreeMap::new(),
            write_try: BTreeMap::new(),
            then_writes: BTreeMap::new(),
            wrote_unguarded: false,
        }
    }

    pub(crate) fn design() -> World {
        World::new(Rules::DESIGN, Habits::DESIGN)
    }

    fn b_now_ms(&self) -> u64 {
        self.now_ms.saturating_add_signed(self.b_ahead_ms)
    }

    // ---- disks ----------------------------------------------------------------------------

    /// A's disk takes what A holds before A acts on it. Without that habit the disk gets each
    /// write only as the next one is made, so a restart loses the last.
    fn a_writes(&mut self) {
        let bindings: Vec<&Binding> = self.a.iter().collect();
        let now = serde_json::to_string(&bindings).expect("bindings serialize");
        if self.habits.asked_writes_ahead {
            self.a_disk = now;
        } else if let Some(before) = self.a_unwritten.replace(now) {
            self.a_disk = before;
        }
    }

    fn b_writes(&mut self) {
        let records: Vec<&Record> = self.b.iter().collect();
        let now = serde_json::to_string(&records).expect("records serialize");
        if self.habits.acting_writes_ahead {
            self.b_disk = now;
        } else if let Some(before) = self.b_unwritten.replace(now) {
            self.b_disk = before;
        }
    }

    fn a_apply(&mut self, change: Change) {
        if !change.touched.is_empty() {
            self.a_writes();
        }
        for effect in change.effects {
            match effect {
                Effect::SendTry { use_id, try_number, deadline_at_ms, .. } => {
                    self.send(Msg::Try { use_id, try_number, deadline_at_ms });
                }
                Effect::SendCancel { use_id, try_number, deadline_at_ms, .. } => {
                    self.send(Msg::Cancel { use_id, try_number, deadline_at_ms });
                }
                Effect::Tell { use_id, try_number, ending, .. } => {
                    self.heard.push((use_id, try_number, ending));
                }
            }
        }
    }

    fn send(&mut self, msg: Msg) {
        if !self.soup.contains(&msg) {
            self.soup.push(msg);
        }
    }

    // ---- the caller -----------------------------------------------------------------------

    pub(crate) fn call(&mut self) -> Called {
        let fresh = UseId(format!("u{}", self.minted + 1));
        let call = Call {
            caller: caller(),
            operation: OPERATION.into(),
            work: Work { verb: Verb::Compact, target: "p1".into() },
            acting: "b".into(),
            give_up_after_ms: 10 * MINUTE_MS,
            fresh,
        };
        let (called, change) = self.a.call(call, self.now_ms);
        if let Called::Began { use_id, try_number, .. } = &called {
            if self.bound.as_ref() != Some(use_id) {
                self.minted += 1;
                // A name bound again without `forget` began a new use because the old one's
                // time ran out, unless A lost the binding, which is no new use to the caller.
                if self.bound.is_some() && !self.lost_binding {
                    self.epoch += 1;
                }
                self.lost_binding = false;
                self.owner.insert(use_id.clone(), self.epoch);
                self.bound = Some(use_id.clone());
            }
            self.began.insert(use_id.clone(), *try_number);
        }
        self.a_apply(change);
        called
    }

    pub(crate) fn cancel(&mut self) {
        let change = self.a.cancel(&caller(), OPERATION, self.now_ms);
        self.a_apply(change);
    }

    pub(crate) fn forget(&mut self) {
        let change = self.a.forget(&caller(), OPERATION, self.now_ms);
        if self.bound.take().is_some() {
            self.epoch += 1;
        }
        self.a_apply(change);
    }

    // ---- A's own steps --------------------------------------------------------------------

    pub(crate) fn a_send(&mut self, use_id: &UseId) {
        let change = self.a.send(use_id);
        self.a_apply(change);
    }

    pub(crate) fn a_hear(&mut self, use_id: &UseId, try_number: u32, ending: Ending) {
        let change = self.a.heard(use_id, try_number, ending, self.now_ms);
        self.a_apply(change);
    }

    /// Delivers to A every ending in the soup, oldest first.
    pub(crate) fn a_hears_all(&mut self) {
        for msg in self.soup.clone() {
            if let Msg::Ending { use_id, try_number, ending } = msg {
                self.a_hear(&use_id, try_number, ending);
            }
        }
    }

    pub(crate) fn advance(&mut self, by_ms: u64) {
        self.now_ms += by_ms;
        let change = self.a.deadlines(self.now_ms);
        self.a_apply(change);
        let change = self.a.expire(self.now_ms);
        self.a_apply(change);
        if !self.b.expire(self.b_now_ms()).is_empty() {
            self.b_writes();
        }
    }

    pub(crate) fn a_restarts(&mut self) {
        let kept: Vec<Binding> = serde_json::from_str(&self.a_disk).expect("bindings parse");
        let held = self.bound.as_ref().is_some_and(|use_id| self.a.get(use_id).is_some());
        self.a = Bindings::restored(self.rules, kept, 0);
        self.a_unwritten = None;
        let holds = self.bound.as_ref().is_some_and(|use_id| self.a.get(use_id).is_some());
        self.lost_binding |= held && !holds;
    }

    // ---- B's own steps --------------------------------------------------------------------

    fn answer(&mut self, use_id: &UseId, try_number: u32, ending: Ending) {
        self.send(Msg::Ending { use_id: use_id.clone(), try_number, ending });
    }

    fn tell(&mut self, told: Option<acting::Told>) {
        if let Some(told) = told {
            self.b_writes();
            self.answer(&told.use_id, told.try_number, told.ending);
        }
    }

    /// Delivers one message of the soup to B. `accept` is whether B, taking a try up, finds
    /// nothing else to refuse it for.
    pub(crate) fn deliver(&mut self, msg: &Msg, accept: bool) {
        let (Msg::Try { use_id, try_number, deadline_at_ms }
        | Msg::Cancel { use_id, try_number, deadline_at_ms }) = msg
        else {
            return;
        };
        let arrival = Arrival {
            use_id: use_id.clone(),
            try_number: *try_number,
            deadline_at_ms: *deadline_at_ms,
            asker: "a".into(),
        };
        if matches!(msg, Msg::Try { .. }) {
            match self.b.on_try(&arrival, self.b_now_ms()) {
                Tried::TakeUp if self.guard_holds && accept => self.b_writes(),
                Tried::TakeUp => {
                    let ending = if self.guard_holds {
                        Ending::refused(Reason::NoAgent)
                    } else {
                        Ending::guard(GuardWord::Session)
                    };
                    let told = self.b.ended(use_id, ending);
                    self.tell(told);
                }
                Tried::Answer(ending) => {
                    self.b_writes();
                    self.answer(use_id, *try_number, ending);
                }
                Tried::Underway => self.b_writes(),
                Tried::Nothing => {}
            }
        } else {
            match self.b.on_cancel(&arrival) {
                Cancelled::Drop(ending) | Cancelled::Answer(ending) => {
                    self.b_writes();
                    self.answer(use_id, *try_number, ending);
                }
                Cancelled::Underway => self.b_writes(),
                Cancelled::Nothing => {}
            }
        }
    }

    pub(crate) fn deliver_try(&mut self, use_id: &UseId, try_number: u32) {
        let msg = self.find(|msg| {
            matches!(msg, Msg::Try { use_id: u, try_number: n, .. } if u == use_id && *n == try_number)
        });
        self.deliver(&msg, true);
    }

    pub(crate) fn deliver_cancel(&mut self, use_id: &UseId, try_number: u32) {
        let msg = self.find(|msg| {
            matches!(msg, Msg::Cancel { use_id: u, try_number: n, .. } if u == use_id && *n == try_number)
        });
        self.deliver(&msg, true);
    }

    fn find(&self, wanted: impl Fn(&Msg) -> bool) -> Msg {
        self.soup.iter().find(|msg| wanted(msg)).cloned().expect("the message was sent")
    }

    /// B begins the first line of a queued use: it records `started`, checks `expect` again, and
    /// writes.
    pub(crate) fn b_starts(&mut self, use_id: &UseId) {
        if !self.b.started(use_id) {
            return;
        }
        self.b_writes();
        if self.habits.check_before_write && !self.guard_holds {
            let told = self.b.ended(use_id, Ending::guard(GuardWord::Session));
            self.tell(told);
            return;
        }
        let try_number = self.b.get(use_id).expect("a started use").try_number;
        *self.writes.entry(use_id.clone()).or_default() += 1;
        self.write_try.insert(use_id.clone(), try_number);
        self.wrote_unguarded |= !self.guard_holds;
    }

    pub(crate) fn b_line_taken(&mut self, use_id: &UseId) {
        if self.b.line_taken(use_id) {
            self.b_writes();
        }
    }

    pub(crate) fn b_then_starts(&mut self, use_id: &UseId) {
        if self.b.then_begun(use_id) {
            self.b_writes();
            *self.then_writes.entry(use_id.clone()).or_default() += 1;
        }
    }

    /// B's work on a use ends, in the way its standing allows. `well` is whether a step that
    /// was begun took effect.
    pub(crate) fn b_ends(&mut self, use_id: &UseId, well: bool) {
        let Some(record) = self.b.get(use_id) else { return };
        let ending = match (&record.standing, well) {
            (acting::Standing::Queued, _) => Ending::gave_up(Reason::NotReady),
            (acting::Standing::Line | acting::Standing::ThenBegun, true) => Ending::done(),
            (acting::Standing::Line, false) => Ending::unknown(Reason::Interrupted),
            (acting::Standing::Then, _) => {
                Ending::guard(GuardWord::ContextGeneration).at(Step::Then)
            }
            (acting::Standing::ThenBegun, false) => {
                Ending::unknown(Reason::Interrupted).at(Step::Then)
            }
            (acting::Standing::Ended(_), _) => return,
        };
        let told = self.b.ended(use_id, ending);
        self.tell(told);
    }

    pub(crate) fn b_restarts(&mut self) {
        let kept: Vec<Record> = serde_json::from_str(&self.b_disk).expect("records parse");
        self.b = Records::restored(self.rules, kept);
        self.b_unwritten = None;
        let told = self.b.restarted();
        self.b_writes();
        for told in told {
            self.answer(&told.use_id, told.try_number, told.ending);
        }
    }

    // ---- the six properties of section 4.4 --------------------------------------------------

    /// The names of the properties that do not hold, as `docs/models/README.md` names them.
    pub(crate) fn broken(&self) -> Vec<&'static str> {
        let count = |counts: &BTreeMap<UseId, u32>, use_id: &UseId| {
            counts.get(use_id).copied().unwrap_or(0)
        };
        let mut broken = Vec::new();

        let acts_once =
            (1..=self.epoch).all(|epoch| {
                let uses = self.owner.iter().filter(|(_, owner)| **owner == epoch);
                uses.map(|(use_id, _)| count(&self.writes, use_id)).sum::<u32>() <= 1
            }) && self.owner.keys().all(|u| count(&self.then_writes, u) <= count(&self.writes, u));
        if !acts_once {
            broken.push("actsOnce");
        }

        let ends_once = self.heard.iter().enumerate().all(|(index, (use_id, try_number, _))| {
            !self.heard[..index].iter().any(|(u, n, _)| u == use_id && n == try_number)
        });
        if !ends_once {
            broken.push("endsOnce");
        }

        let done_is_true = self.heard.iter().all(|(use_id, _, ending)| {
            let acted = ending.outcome == muster_verbs::Outcome::Done || ending.step == Step::Then;
            !acted || count(&self.writes, use_id) >= 1
        });
        if !done_is_true {
            broken.push("doneIsTrue");
        }

        let nothing_is_true = self.heard.iter().all(|(use_id, try_number, ending)| {
            !ending.did_nothing()
                || self.write_try.get(use_id).is_none_or(|wrote| wrote > try_number)
        });
        if !nothing_is_true {
            broken.push("nothingIsTrue");
        }

        let sticky_is_last = self.heard.iter().all(|(use_id, try_number, ending)| {
            !ending.is_last() || self.began.get(use_id) == Some(try_number)
        });
        if !sticky_is_last {
            broken.push("stickyIsLast");
        }

        if self.wrote_unguarded {
            broken.push("guardsHeld");
        }
        broken
    }
}
