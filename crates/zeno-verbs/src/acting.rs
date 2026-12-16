//! The record: what the daemon that acts keeps for each use it has seen, and section 4.4's two
//! tables for a try and for a cancel.
//!
//! Every function that changes a record says so, and the caller writes the record before it
//! takes the step the record covers: `started` before a first write to the pane, an ending
//! before it is told.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::HOUR_MS;
use crate::rules::Rules;
use crate::words::{Ending, Reason, Step, UseId};

/// How long a record is kept past the latest deadline seen under its use.
pub const KEPT_PAST_DEADLINE_MS: u64 = 48 * HOUR_MS;
/// A try that would start work this long after its deadline starts none.
pub const LATE_AFTER_MS: u64 = 12 * HOUR_MS;

/// How a use stands at the daemon that acts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// Taken up, with nothing written.
    Queued,
    /// `started` at step `line`: the first line is being written, or was.
    Line,
    /// `started` at step `then`: the first line took effect and the prompt waits, not begun.
    Then,
    /// The prompt is being typed, or was.
    ThenBegun,
    Ended(Ending),
}

impl Standing {
    pub fn is_live(&self) -> bool {
        !matches!(self, Standing::Ended(_))
    }

    /// The use's first line was written, or may have been, and nothing of it waits that a
    /// cancel could still take back. At `Then` the prompt still waits.
    pub fn wrote_all_it_will(&self) -> bool {
        match self {
            Standing::Queued | Standing::Then => false,
            Standing::Line | Standing::ThenBegun => true,
            Standing::Ended(ending) => !ending.did_nothing(),
        }
    }

    /// Nothing was written under the use, so a higher-numbered try may be taken up.
    fn did_nothing(&self) -> bool {
        matches!(self, Standing::Ended(ending) if ending.did_nothing())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub use_id: UseId,
    /// The highest try number seen under the use.
    pub try_number: u32,
    /// The latest deadline seen under the use, in a try or a cancel.
    pub latest_deadline_at_ms: u64,
    pub standing: Standing,
    /// Where the use's endings go: the daemon that was asked.
    pub asker: String,
}

/// A try or a cancel as it arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub use_id: UseId,
    pub try_number: u32,
    pub deadline_at_ms: u64,
    pub asker: String,
}

/// What to do with a try (section 4.4's first table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tried {
    /// A lower number than the record's.
    Nothing,
    /// Take the try up with its own fields: check its guards, then queue it or end it. The record
    /// stands at `queued` under the try's number.
    TakeUp,
    /// Work of the use is queued or started. It goes on as it was taken up, and its ending is
    /// told under the record's number.
    Underway,
    /// Answer with this ending, from the record. No guard is checked and no field compared.
    Answer(Ending),
}

/// What to do with a cancel (section 4.4's second table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cancelled {
    Nothing,
    /// Drop the use's queued work, or its waiting prompt, and tell this ending.
    Drop(Ending),
    /// The use has begun to write. It ends as it really ends, and that ending is told.
    Underway,
    Answer(Ending),
}

/// An ending to tell the daemon that was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub use_id: UseId,
    pub try_number: u32,
    pub asker: String,
    pub ending: Ending,
}

#[derive(Clone, Debug)]
pub struct Records {
    rules: Rules,
    uses: BTreeMap<UseId, Record>,
}

impl Records {
    pub fn new(rules: Rules) -> Records {
        Records { rules, uses: BTreeMap::new() }
    }

    pub fn restored(rules: Rules, kept: impl IntoIterator<Item = Record>) -> Records {
        let uses = kept.into_iter().map(|record| (record.use_id.clone(), record)).collect();
        Records { rules, uses }
    }

    pub fn get(&self, use_id: &UseId) -> Option<&Record> {
        self.uses.get(use_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Record> {
        self.uses.values()
    }

    /// A try arrives. The rows are tried in the table's order, so `late` matters only to a try
    /// that would start work.
    pub fn on_try(&mut self, arrival: &Arrival, now_ms: u64) -> Tried {
        let rules = self.rules;
        let number = arrival.try_number;
        if let Some(record) = self.uses.get_mut(&arrival.use_id) {
            if rules.try_numbers && number < record.try_number {
                return Tried::Nothing;
            }
            record.latest_deadline_at_ms = record.latest_deadline_at_ms.max(arrival.deadline_at_ms);
            let repeat = number > record.try_number;
            match &record.standing {
                Standing::Ended(ending) if rules.try_numbers && !repeat => {
                    return Tried::Answer(ending.clone());
                }
                Standing::Ended(ending) if !ending.did_nothing() => {
                    // Kept marked, so a second copy of this try is answered as the first was.
                    let again = ending.clone().again();
                    record.try_number = number;
                    record.standing = Standing::Ended(again.clone());
                    return Tried::Answer(again);
                }
                Standing::Ended(_) => {}
                _ => {
                    record.try_number = record.try_number.max(number);
                    return Tried::Underway;
                }
            }
        }

        let late = now_ms > arrival.deadline_at_ms.saturating_add(LATE_AFTER_MS);
        if rules.late_does_nothing && late {
            let ending = Ending::gave_up(Reason::Late);
            self.keep(arrival, Standing::Ended(ending.clone()));
            return Tried::Answer(ending);
        }
        self.write(arrival, Standing::Queued);
        Tried::TakeUp
    }

    /// A cancel arrives. It takes back what the use has queued and not typed, and erases nothing.
    pub fn on_cancel(&mut self, arrival: &Arrival) -> Cancelled {
        let rules = self.rules;
        let number = arrival.try_number;
        let Some(record) = self.uses.get_mut(&arrival.use_id) else {
            self.keep(arrival, Standing::Ended(Ending::cancelled()));
            return Cancelled::Answer(Ending::cancelled());
        };
        if rules.try_numbers && number < record.try_number {
            return Cancelled::Nothing;
        }
        record.latest_deadline_at_ms = record.latest_deadline_at_ms.max(arrival.deadline_at_ms);
        let later = !rules.try_numbers || number > record.try_number;
        let raised = record.try_number.max(number);
        match record.standing.clone() {
            Standing::Ended(ending) if ending.did_nothing() && !later => Cancelled::Answer(ending),
            Standing::Ended(ending) if ending.did_nothing() => {
                self.keep(arrival, Standing::Ended(Ending::cancelled()));
                Cancelled::Answer(Ending::cancelled())
            }
            Standing::Queued => {
                self.keep(arrival, Standing::Ended(Ending::cancelled()));
                Cancelled::Drop(Ending::cancelled())
            }
            Standing::Then => {
                let ending = Ending::cancelled().at(Step::Then);
                self.keep(arrival, Standing::Ended(ending.clone()));
                Cancelled::Drop(ending)
            }
            Standing::Line | Standing::ThenBegun => {
                record.try_number = raised;
                Cancelled::Underway
            }
            Standing::Ended(ending) => {
                // Kept marked, as a higher try keeps it, so a second copy is answered the same.
                let ending = if number > record.try_number { ending.again() } else { ending };
                record.try_number = raised;
                record.standing = Standing::Ended(ending.clone());
                Cancelled::Answer(ending)
            }
        }
    }

    /// The first line is about to be written. False when the use is no longer queued, as after
    /// a cancel, and then nothing may be written.
    #[must_use]
    pub fn started(&mut self, use_id: &UseId) -> bool {
        self.step(use_id, &Standing::Queued, Standing::Line)
    }

    /// The first line took effect, and a `then_prompt` now waits.
    #[must_use]
    pub fn line_taken(&mut self, use_id: &UseId) -> bool {
        self.step(use_id, &Standing::Line, Standing::Then)
    }

    /// The prompt is about to be typed. False when it no longer waits.
    #[must_use]
    pub fn then_begun(&mut self, use_id: &UseId) -> bool {
        self.step(use_id, &Standing::Then, Standing::ThenBegun)
    }

    fn step(&mut self, use_id: &UseId, from: &Standing, to: Standing) -> bool {
        match self.uses.get_mut(use_id) {
            Some(record) if record.standing == *from => {
                record.standing = to;
                true
            }
            _ => false,
        }
    }

    /// The use's work ended. The ending is told under the record's number, which a repeat or a
    /// cancel may have raised since the work was taken up. None when the use has no work, so an
    /// ending is told once.
    pub fn ended(&mut self, use_id: &UseId, ending: Ending) -> Option<Told> {
        let record = self.uses.get(use_id).filter(|record| record.standing.is_live())?;
        let told = Told {
            use_id: use_id.clone(),
            try_number: record.try_number,
            asker: record.asker.clone(),
            ending: ending.clone(),
        };
        let arrival = Arrival {
            use_id: use_id.clone(),
            try_number: record.try_number,
            deadline_at_ms: record.latest_deadline_at_ms,
            asker: record.asker.clone(),
        };
        self.keep(&arrival, Standing::Ended(ending));
        Some(told)
    }

    /// The daemon restarted or handed off, and what it had queued is gone. A use still `queued`
    /// did nothing. One that had begun a step may have written it.
    pub fn restarted(&mut self) -> Vec<Told> {
        let live: Vec<(UseId, Ending)> = self
            .uses
            .values()
            .filter_map(|record| {
                let ending = match record.standing {
                    Standing::Queued => Ending::gave_up(Reason::Restarted),
                    Standing::Line => Ending::unknown(Reason::Interrupted),
                    Standing::Then => Ending::gave_up(Reason::Restarted).at(Step::Then),
                    Standing::ThenBegun => Ending::unknown(Reason::Interrupted).at(Step::Then),
                    Standing::Ended(_) => return None,
                };
                Some((record.use_id.clone(), ending))
            })
            .collect();
        live.into_iter().filter_map(|(use_id, ending)| self.ended(&use_id, ending)).collect()
    }

    /// Forgets each use whose work has ended and whose latest deadline is two days gone. The
    /// uses forgotten are returned.
    pub fn expire(&mut self, now_ms: u64) -> Vec<UseId> {
        let over: Vec<UseId> = self
            .uses
            .values()
            .filter(|record| {
                let until = record.latest_deadline_at_ms.saturating_add(KEPT_PAST_DEADLINE_MS);
                !record.standing.is_live() && now_ms >= until
            })
            .map(|record| record.use_id.clone())
            .collect();
        for use_id in &over {
            self.uses.remove(use_id);
        }
        over
    }

    /// Keeps an ending as the rules say: one that did nothing, with its number, so a late copy
    /// of the same try does nothing, and every other so no later try acts.
    fn keep(&mut self, arrival: &Arrival, standing: Standing) {
        let kept =
            if standing.did_nothing() { self.rules.keep_nothing } else { self.rules.keep_sticky };
        if kept || standing.is_live() {
            self.write(arrival, standing);
        } else {
            self.uses.remove(&arrival.use_id);
        }
    }

    fn write(&mut self, arrival: &Arrival, standing: Standing) {
        let latest =
            self.uses.get(&arrival.use_id).map_or(0, |record| record.latest_deadline_at_ms);
        let record = Record {
            use_id: arrival.use_id.clone(),
            try_number: arrival.try_number,
            latest_deadline_at_ms: latest.max(arrival.deadline_at_ms),
            standing,
            asker: arrival.asker.clone(),
        };
        self.uses.insert(arrival.use_id.clone(), record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_wrote_all_it_will_once_nothing_of_it_waits() {
        let cases = [
            (Standing::Queued, false),
            (Standing::Line, true),
            (Standing::Then, false),
            (Standing::ThenBegun, true),
            (Standing::Ended(Ending::done()), true),
            (Standing::Ended(Ending::unknown(Reason::Interrupted)), true),
            (Standing::Ended(Ending::cancelled()), false),
            (Standing::Ended(Ending::refused(Reason::Busy)), false),
        ];
        for (standing, wrote) in cases {
            assert_eq!(standing.wrote_all_it_will(), wrote, "{standing:?}");
        }
    }
}
