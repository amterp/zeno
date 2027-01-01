//! Which requests of a program have yet to end, and what the person did that it may ask them about.

use std::collections::{BTreeMap, VecDeque};

/// How many requests may wait for an answer.
pub(crate) const MOST_WAITING: usize = 256;
/// How many there may be with those whose answer the program has not read.
const MOST: usize = 2 * MOST_WAITING;
/// How many of the last things that the person did are remembered.
const MOST_GESTURES: usize = 1_000;

#[derive(Debug, Default)]
pub(crate) struct UnderWay {
    /// By the number that the program gave each, which it may use again once it is gone from here.
    requests: BTreeMap<u64, Standing>,
    /// The numbers of the messages that told what the person did, oldest first.
    gestures: VecDeque<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Waits,
    /// The answer has yet to leave.
    Answered,
    /// A list that is open until the program closes it.
    Open {
        is_told: bool,
    },
}

impl UnderWay {
    /// Takes a request. False when too many wait already, and then it is to be answered so.
    pub(crate) fn begin(&mut self, id: u64) -> Result<bool, String> {
        if self.requests.contains_key(&id) {
            return Err(format!("`id`: the request {id} is not over, so its number is taken"));
        }
        if self.requests.len() >= MOST {
            return Err(format!("{MOST} requests have an answer that the program has not read"));
        }
        let waiting = self.requests.values().filter(|standing| **standing == Standing::Waits);
        let has_room = waiting.count() < MOST_WAITING;
        self.requests.insert(id, Standing::Waits);
        Ok(has_room)
    }

    /// Notes that the request gets its answer. False when it has one.
    pub(crate) fn answered(&mut self, id: u64) -> bool {
        self.moves(id, Standing::Answered)
    }

    /// Notes that the request opened a list, which its answer says. False when it has one.
    pub(crate) fn opened(&mut self, id: u64) -> bool {
        self.moves(id, Standing::Open { is_told: false })
    }

    fn moves(&mut self, id: u64, to: Standing) -> bool {
        let waits = self.requests.get_mut(&id).filter(|standing| **standing == Standing::Waits);
        waits.map(|standing| *standing = to).is_some()
    }

    pub(crate) fn waits(&self, id: u64) -> bool {
        self.requests.get(&id) == Some(&Standing::Waits)
    }

    pub(crate) fn is_list(&self, id: u64) -> bool {
        matches!(self.requests.get(&id), Some(Standing::Open { .. }))
    }

    /// Closes a list. False when `id` is not one.
    pub(crate) fn close(&mut self, id: u64) -> bool {
        match self.requests.get(&id) {
            Some(Standing::Open { is_told: true }) => drop(self.requests.remove(&id)),
            Some(Standing::Open { is_told: false }) => {
                self.requests.insert(id, Standing::Answered);
            }
            _ => return false,
        }
        true
    }

    /// The answer to the request has left.
    pub(crate) fn told(&mut self, id: u64) {
        match self.requests.get_mut(&id) {
            Some(Standing::Open { is_told }) => *is_told = true,
            _ => drop(self.requests.remove(&id)),
        }
    }

    /// Remembers that the message `seq` told of something that the person did.
    pub(crate) fn did(&mut self, seq: u64) {
        self.gestures.push_back(seq);
        if self.gestures.len() > MOST_GESTURES {
            self.gestures.pop_front();
        }
    }

    pub(crate) fn is_of_person(&self, seq: u64) -> bool {
        self.gestures.contains(&seq)
    }
}
