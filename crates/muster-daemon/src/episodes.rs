use std::collections::{BTreeMap, BTreeSet};

use muster_daemon_proto as proto;
use serde::{Deserialize, Serialize};

use crate::pane::TypedBy;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Saved {
    pub(crate) state: i32,
    pub(crate) state_since_ms: Option<u64>,
    pub(crate) turn: Option<proto::PaneTurn>,
    pub(crate) work: Option<proto::PaneWork>,
    pub(crate) rest: Option<proto::PaneEpisode>,
    pub(crate) block: Option<proto::PaneEpisode>,
    pub(crate) wait: Option<proto::PaneWait>,
    pub(crate) orphan: Option<proto::PaneOrphan>,
    pub(crate) wait_end: WaitEnd,
    numbers: Numbers,
    posts_used: BTreeMap<String, BTreeSet<u64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WaitEnd {
    pub(crate) pid: Option<u32>,
    pub(crate) process_started: Option<u64>,
    pub(crate) sender: Option<String>,
    pub(crate) carried: bool,
}

impl Saved {
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub(crate) fn closed(&mut self, closing: u64) {
        self.numbers.closing = closing;
    }

    pub(crate) fn last_closing(&self) -> u64 {
        self.numbers.closing
    }

    pub(crate) fn reopened_after(&self) -> Option<u64> {
        (self.numbers.closing != 0).then_some(self.numbers.closing)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Numbers {
    turn: u64,
    work: u64,
    rest: u64,
    block: u64,
    wait: u64,
    unread: u64,
    orphan: u64,
    closing: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Post {
    pub(crate) group: String,
    pub(crate) number: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Episodes {
    pub(crate) hooks_live: bool,
    numbers: Numbers,
    posts_used: BTreeMap<String, BTreeSet<u64>>,
    posts_for_next_turn: BTreeSet<Post>,
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    posts_for_work: BTreeSet<Post>,
    sampled_turn: u64,
    posts_generation: u64,
    last_post_turn: Option<u64>,
    recovered: Option<Saved>,
}

impl Episodes {
    pub(crate) fn saved(&self, pane: &proto::Pane) -> Saved {
        let recovering = self.recovered.as_ref();
        Saved {
            state: pane.shown_state() as i32,
            state_since_ms: pane.state_since_ms,
            turn: pane.turn,
            work: pane.work,
            rest: pane.rest.or_else(|| recovering.and_then(|saved| saved.rest)),
            block: pane.block.or_else(|| recovering.and_then(|saved| saved.block)),
            wait: pane.wait.clone(),
            orphan: pane.orphan.clone(),
            wait_end: WaitEnd::default(),
            numbers: self.numbers.clone(),
            posts_used: self.posts_used.clone(),
        }
    }

    pub(crate) fn restore(saved: Saved, pane: &mut proto::Pane) -> Self {
        pane.reopened_after = saved.reopened_after();
        pane.turn = saved.turn;
        pane.work = saved.work;
        pane.wait.clone_from(&saved.wait);
        pane.orphan.clone_from(&saved.orphan);
        Self {
            numbers: saved.numbers.clone(),
            posts_used: saved.posts_used.clone(),
            recovered: Some(saved),
            ..Self::default()
        }
    }

    pub(crate) fn handoff(
        saved: &Saved,
        pane: &mut proto::Pane,
        turn_serial: u64,
        work_before_turn: Option<proto::handoff::TurnWork>,
        now_ms: u64,
    ) -> Self {
        let mut episodes = Self {
            numbers: saved.numbers.clone(),
            posts_used: saved.posts_used.clone(),
            sampled_turn: turn_serial,
            work_before_turn,
            ..Self::default()
        };
        if let Some(unread) = &mut pane.unread_input {
            episodes.numbers.unread = episodes.numbers.unread.max(unread.number);
            unread.number = next(&mut episodes.numbers.unread);
            unread.since_ms = now_ms;
        }
        episodes
    }

    pub(crate) fn established(&mut self, pane: &mut proto::Pane, turn_serial: u64) {
        if let Some(saved) = self.recovered.take() {
            let state = pane.shown_state();
            if state as i32 == saved.state {
                pane.state_since_ms = saved.state_since_ms.or(pane.state_since_ms);
                if pane.turn.is_some() {
                    self.sampled_turn = turn_serial;
                }
            }
            if matches!(
                state,
                proto::PaneState::Idle | proto::PaneState::Done | proto::PaneState::Unknown
            ) {
                pane.rest = saved.rest;
            }
            if state == proto::PaneState::Blocked {
                pane.block = saved.block;
            }
        }
    }

    pub(crate) fn rest(&mut self, pane: &mut proto::Pane, at_rest: bool, now_ms: u64) {
        if at_rest {
            pane.rest.get_or_insert_with(|| opened(&mut self.numbers.rest, now_ms));
        } else {
            pane.rest = None;
        }
    }

    pub(crate) fn block(&mut self, pane: &mut proto::Pane, blocked: bool, new: bool, now_ms: u64) {
        if blocked {
            if new || pane.block.is_none() {
                pane.block = Some(opened(&mut self.numbers.block, now_ms));
            }
        } else {
            pane.block = None;
        }
    }

    pub(crate) fn unread(&mut self, pane: &proto::Pane, unread: &mut proto::UnreadInput) {
        if let Some(prior) = pane.unread_input.as_ref().filter(|prior| prior.pid == unread.pid) {
            unread.number = prior.number;
            unread.since_ms = prior.since_ms;
        } else {
            unread.number = next(&mut self.numbers.unread);
        }
    }

    pub(crate) fn wait(&mut self, mut wait: proto::PaneWait) -> proto::PaneWait {
        wait.number = next(&mut self.numbers.wait);
        wait
    }

    pub(crate) fn closing(&mut self) -> u64 {
        next(&mut self.numbers.closing)
    }

    pub(crate) fn orphan(
        &mut self,
        maker: String,
        maker_label: Option<String>,
        maker_closing: u64,
        since_ms: u64,
        kept: bool,
    ) -> proto::PaneOrphan {
        proto::PaneOrphan {
            number: next(&mut self.numbers.orphan),
            since_ms,
            maker,
            maker_label,
            maker_closing,
            kept,
        }
    }

    pub(crate) fn orphan_after(&mut self, pane: &mut proto::Pane, maker: &proto::ClosedPane) {
        let Some(number) = maker.closing else { return };
        pane.orphan = Some(self.orphan(
            maker.pane.clone(),
            maker.label.clone().or_else(|| Some(maker.callsign.clone())),
            number,
            maker.closed_at_ms,
            true,
        ));
    }

    pub(crate) fn turn_and_posts(&self) -> (u64, u64) {
        (self.sampled_turn, self.posts_generation)
    }

    pub(crate) fn woken_for(
        &mut self,
        pane: &mut proto::Pane,
        (before_turn, before_posts): (u64, u64),
        posts: impl IntoIterator<Item = Post>,
    ) -> bool {
        if self.sampled_turn == before_turn {
            if self.posts_generation == before_posts {
                self.posts_for_next_turn.extend(posts);
            }
            return false;
        }
        let Some(turn) = pane.turn.filter(|turn| turn.by() == proto::pane_turn::By::Message) else {
            return false;
        };
        if self.sampled_turn != before_turn + 1 {
            return false;
        }
        let reported =
            self.last_post_turn == Some(self.sampled_turn) && self.posts_generation != before_posts;
        if self.posts_generation != before_posts && !reported {
            return false;
        }
        let mut new = false;
        for post in posts {
            if self.posts_used.entry(post.group.clone()).or_default().insert(post.number) {
                self.posts_for_work.insert(post);
                new = true;
            }
        }
        let number = |work: proto::PaneWork| work.number;
        let previous = self.work_before_turn.and_then(|work| work.previous);
        if new && pane.work.map(number) == previous.map(number) {
            pane.work = Some(proto::PaneWork {
                number: next(&mut self.numbers.work),
                since_ms: turn.since_ms,
                reported,
            });
            return true;
        }
        false
    }

    pub(crate) fn reported_work(&mut self, pane: &mut proto::Pane, turn_serial: u64) -> bool {
        self.posts_generation += 1;
        self.last_post_turn = Some(turn_serial);
        self.posts_for_next_turn.clear();
        let Some(work) = pane.work.as_mut().filter(|work| !work.reported) else { return false };
        work.reported = true;
        true
    }

    pub(crate) fn turn(
        &mut self,
        pane: &mut proto::Pane,
        serial: u64,
        by: Option<TypedBy>,
        now_ms: u64,
    ) -> bool {
        use proto::pane_turn::By;
        if serial == 0 {
            return false;
        }
        let by = match by {
            Some(TypedBy::Someone) => By::Typed,
            Some(TypedBy::Doorbell) => By::Message,
            Some(TypedBy::Chore) => By::Chore,
            None => By::Unknown,
        };
        if self.sampled_turn == serial
            && let Some(turn) = &mut pane.turn
        {
            if by == By::Chore && turn.by() != By::Chore {
                turn.set_by(by);
                self.retract_work(pane);
            }
            return false;
        }
        self.sampled_turn = serial;
        let first_work = pane.work.is_none();
        pane.turn = Some(proto::PaneTurn {
            number: next(&mut self.numbers.turn),
            since_ms: now_ms,
            by: by.into(),
        });
        let posts = std::mem::take(&mut self.posts_for_next_turn);
        self.work_before_turn = Some(proto::handoff::TurnWork { previous: pane.work });
        self.posts_for_work.clear();
        if by == By::Chore {
            return true;
        }
        let new_posts = posts.into_iter().filter(|post| {
            self.posts_used.get(&post.group).is_none_or(|used| !used.contains(&post.number))
        });
        if by == By::Message {
            self.posts_for_work.extend(new_posts);
        }
        if (first_work && by != By::Message) || by == By::Typed || !self.posts_for_work.is_empty() {
            for post in &self.posts_for_work {
                self.posts_used.entry(post.group.clone()).or_default().insert(post.number);
            }
            pane.work = Some(proto::PaneWork {
                number: next(&mut self.numbers.work),
                since_ms: now_ms,
                reported: false,
            });
        }
        true
    }

    fn retract_work(&mut self, pane: &mut proto::Pane) {
        if let Some(before) = self.work_before_turn {
            let reported = pane.work.is_some_and(|work| work.reported);
            pane.work = before.previous.map(|mut work| {
                work.reported |= reported;
                work
            });
        }
        for post in std::mem::take(&mut self.posts_for_work) {
            if let Some(used) = self.posts_used.get_mut(&post.group) {
                used.remove(&post.number);
            }
        }
    }
}

fn next(number: &mut u64) -> u64 {
    *number += 1;
    *number
}

fn opened(number: &mut u64, since_ms: u64) -> proto::PaneEpisode {
    proto::PaneEpisode { number: next(number), since_ms }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_dialogs_at_the_same_millisecond_have_distinct_numbers() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        episodes.block(&mut pane, true, false, 420);
        let first = pane.block.unwrap();
        episodes.block(&mut pane, true, true, 420);
        let second = pane.block.unwrap();
        assert_eq!(second.since_ms, first.since_ms);
        assert_eq!(second.number, first.number + 1);
    }

    #[test]
    fn a_wake_can_only_begin_one_stretch_of_work() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        let post = Post { group: "pair".to_string(), number: 7 };
        episodes.woken_for(&mut pane, (0, 0), [post.clone()]);
        episodes.turn(&mut pane, 1, Some(TypedBy::Doorbell), 420);
        let work = pane.work.unwrap();
        assert_eq!(work.since_ms, 420);
        assert!(!work.reported);
        assert!(episodes.reported_work(&mut pane, 1));
        episodes.woken_for(&mut pane, (1, 1), [post]);
        episodes.turn(&mut pane, 2, Some(TypedBy::Doorbell), 425);
        assert_eq!(pane.work, Some(proto::PaneWork { reported: true, ..work }));
    }

    #[test]
    fn a_wake_settling_after_its_turn_begins_counts_from_the_start() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        episodes.turn(&mut pane, 1, Some(TypedBy::Doorbell), 420);
        episodes.woken_for(&mut pane, (0, 0), [Post { group: "pair".to_string(), number: 7 }]);
        assert_eq!(pane.work.unwrap().since_ms, 420);
        episodes.turn(&mut pane, 1, Some(TypedBy::Chore), 425);
        assert!(pane.work.is_none());
        assert_eq!(pane.turn.unwrap().by(), proto::pane_turn::By::Chore);
    }

    #[test]
    fn correcting_a_handed_turn_keeps_earlier_work() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        episodes.turn(&mut pane, 1, Some(TypedBy::Someone), 420);
        let earlier = pane.work.unwrap();
        episodes.turn(&mut pane, 2, None, 425);
        let turn = pane.turn.unwrap();

        let saved = episodes.saved(&pane);
        let mut adopted = Episodes::handoff(&saved, &mut pane, 1, episodes.work_before_turn, 427);
        adopted.turn(&mut pane, 1, Some(TypedBy::Chore), 430);

        assert_eq!(
            pane.turn,
            Some(proto::PaneTurn { by: proto::pane_turn::By::Chore.into(), ..turn })
        );
        assert_eq!(pane.work, Some(earlier));
    }
}
