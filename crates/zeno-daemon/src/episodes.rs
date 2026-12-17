use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeno_daemon_proto as proto;

use crate::pane::TypedBy;
use crate::post_history::{self, Log, Pointer, Snapshot, Used, Written};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) crash: Option<proto::PaneCrash>,
    pub(crate) wait_end: WaitEnd,
    numbers: Numbers,
    #[serde(skip_serializing_if = "Used::is_empty")]
    posts_used: Used,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_log: Option<Pointer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff_posts: Option<HandoffPosts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff_log: Option<post_history::Handoff>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    handoff_restored: bool,
    #[serde(skip)]
    post_snapshot: Option<Snapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct HandoffPosts {
    for_next_turn: BTreeSet<Post>,
    for_work: BTreeSet<Post>,
    generation: u64,
    last_post_turn: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WaitEnd {
    pub(crate) pid: Option<u32>,
    pub(crate) process_started: Option<u64>,
    pub(crate) senders: Vec<String>,
    pub(crate) carried: bool,
}

impl Saved {
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub(crate) fn post_snapshot(&self) -> Option<Snapshot> {
        self.post_snapshot.clone()
    }

    pub(crate) fn post_log_id(&self) -> Option<&str> {
        self.post_log.as_ref().map(|pointer| pointer.id.as_str())
    }

    pub(crate) fn forget_unreadable_post_log(&mut self) {
        self.post_log = None;
        self.index_embedded_posts();
    }

    pub(crate) fn adopt_post_log(&mut self, path: &Path) -> io::Result<()> {
        if let Some(log) = self.handoff_log.take() {
            self.post_snapshot = log.adopt(path)?.snapshot();
        }
        Ok(())
    }

    pub(crate) fn read_posts(&mut self, path: &Path) -> io::Result<()> {
        if let Some(pointer) = &self.post_log {
            self.posts_used = post_history::read(path, pointer)?;
            self.post_snapshot = Log::open(Some(pointer.clone()), &self.posts_used).snapshot();
        }
        Ok(())
    }

    pub(crate) fn index_embedded_posts(&mut self) {
        if self.post_log.is_none() && !self.posts_used.is_empty() {
            self.post_snapshot = Log::open(None, &self.posts_used).snapshot();
        }
    }

    pub(crate) fn write_posts(&mut self, path: &Path) -> io::Result<Option<Written>> {
        let Some(snapshot) = &self.post_snapshot else { return Ok(None) };
        let written = snapshot.stage(path)?;
        self.post_log = Some(written.after.clone());
        self.posts_used = Used::default();
        Ok(Some(written))
    }

    pub(crate) fn carry_posts(&mut self) {
        self.post_log = None;
        self.handoff_log = self.post_snapshot.take().and_then(|snapshot| snapshot.handoff());
    }

    fn take_post_log(&self) -> Log {
        self.post_snapshot
            .as_ref()
            .map_or_else(|| Log::open(self.post_log.clone(), &self.posts_used), Snapshot::log)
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
    crash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Post {
    pub(crate) group: String,
    pub(crate) number: u64,
}

pub(crate) enum WakeResult {
    Unchanged,
    CountedPosts,
    BeganWork,
}

#[derive(Debug, Default)]
pub(crate) struct Episodes {
    pub(crate) hooks_live: bool,
    numbers: Numbers,
    posts_used: Used,
    post_log: Log,
    posts_for_next_turn: BTreeSet<Post>,
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    posts_for_work: BTreeSet<Post>,
    sampled_turn: u64,
    posts_generation: u64,
    last_post_turn: Option<u64>,
    recovered: Option<Saved>,
    restored: bool,
    /// The date of the state that was last looked at for what it opens.
    state_seen_ms: Option<u64>,
}

impl Episodes {
    /// When whatever opens now began: with the pane's state, if that is new, which was dated a
    /// moment before `now_ms` was read.
    pub(crate) fn opening_at(&mut self, pane: &proto::Pane, now_ms: u64) -> u64 {
        let seen_ms = std::mem::replace(&mut self.state_seen_ms, pane.state_since_ms);
        pane.state_since_ms.filter(|_| pane.state_since_ms != seen_ms).unwrap_or(now_ms)
    }

    pub(crate) fn saved(&self, pane: &proto::Pane, carry_posts: bool) -> Saved {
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
            crash: pane.crash.clone(),
            wait_end: WaitEnd::default(),
            numbers: self.numbers.clone(),
            posts_used: if carry_posts { self.posts_used.clone() } else { Used::default() },
            post_log: None,
            post_snapshot: self.post_log.snapshot(),
            handoff_posts: None,
            handoff_log: None,
            handoff_restored: false,
        }
    }

    pub(crate) fn prepare_handoff(&self, saved: &mut Saved) {
        saved.handoff_restored = self.restored;
        saved.carry_posts();
        let posts = HandoffPosts {
            for_next_turn: self.posts_for_next_turn.clone(),
            for_work: self.posts_for_work.clone(),
            generation: self.posts_generation,
            last_post_turn: self.last_post_turn,
        };
        saved.handoff_posts = (posts != HandoffPosts::default()).then_some(posts);
    }

    pub(crate) fn restore(mut saved: Saved, pane: &mut proto::Pane) -> Self {
        pane.reopened_after = saved.reopened_after();
        pane.turn = saved.turn;
        // The prior process cannot finish its turn here. The saved flag can also predate a
        // report that is already durable in the conversation.
        pane.work = saved.work.filter(|work| work.reported);
        pane.wait.clone_from(&saved.wait);
        pane.orphan.clone_from(&saved.orphan);
        // The daemon that looked for its report is gone, and this one does not start again.
        pane.crash =
            saved.crash.clone().map(|crash| proto::PaneCrash { report_pending: false, ..crash });
        Self {
            numbers: saved.numbers.clone(),
            post_log: saved.take_post_log(),
            posts_used: std::mem::take(&mut saved.posts_used),
            recovered: Some(saved),
            restored: true,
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
        let posts = saved.handoff_posts.clone().unwrap_or_default();
        let mut episodes = Self {
            numbers: saved.numbers.clone(),
            posts_used: saved.posts_used.clone(),
            post_log: saved.take_post_log(),
            posts_for_next_turn: posts.for_next_turn,
            posts_for_work: posts.for_work,
            posts_generation: posts.generation,
            last_post_turn: posts.last_post_turn,
            sampled_turn: turn_serial,
            work_before_turn,
            restored: saved.handoff_restored,
            state_seen_ms: pane.state_since_ms,
            ..Self::default()
        };
        if let Some(unread) = &mut pane.unread_input {
            episodes.numbers.unread = episodes.numbers.unread.max(unread.number);
            if unread.number == 0 {
                unread.number = next(&mut episodes.numbers.unread);
            }
            if unread.since_ms == 0 {
                unread.since_ms = now_ms;
            }
        }
        episodes
    }

    pub(crate) fn established(&mut self, pane: &mut proto::Pane, turn_serial: u64) {
        if let Some(saved) = self.recovered.take() {
            let state = pane.shown_state();
            if state as i32 == saved.state {
                pane.state_since_ms = saved.state_since_ms.or(pane.state_since_ms);
                self.state_seen_ms = pane.state_since_ms;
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

    /// Numbers a crash the pane's record holds unnumbered.
    pub(crate) fn crash(&mut self, crash: &mut proto::PaneCrash) {
        if crash.number == 0 {
            crash.number = next(&mut self.numbers.crash);
        }
    }

    pub(crate) fn closing(&mut self) -> u64 {
        next(&mut self.numbers.closing)
    }

    pub(crate) fn orphan(
        &mut self,
        parent: String,
        parent_label: Option<String>,
        parent_closing: u64,
        since_ms: u64,
        kept: bool,
    ) -> proto::PaneOrphan {
        proto::PaneOrphan {
            number: next(&mut self.numbers.orphan),
            since_ms,
            parent,
            parent_label,
            parent_closing,
            kept,
        }
    }

    pub(crate) fn orphan_after(&mut self, pane: &mut proto::Pane, parent: &proto::ClosedPane) {
        let Some(number) = parent.closing else { return };
        pane.orphan = Some(self.orphan(
            parent.pane.clone(),
            parent.name.clone().or_else(|| Some(parent.callsign.clone())),
            number,
            parent.closed_at_ms,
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
    ) -> WakeResult {
        if self.sampled_turn == before_turn {
            if self.posts_generation == before_posts {
                self.posts_for_next_turn.extend(posts);
            }
            return WakeResult::Unchanged;
        }
        let Some(turn) = pane.turn.filter(|turn| turn.by() == proto::pane_turn::By::Message) else {
            return WakeResult::Unchanged;
        };
        if self.sampled_turn != before_turn + 1 {
            return WakeResult::Unchanged;
        }
        let reported =
            self.last_post_turn == Some(self.sampled_turn) && self.posts_generation != before_posts;
        if self.posts_generation != before_posts && !reported {
            return WakeResult::Unchanged;
        }
        let mut new = false;
        for post in posts {
            if self.posts_used.add(&post) {
                self.post_log.changed(post.clone(), true);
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
            return WakeResult::BeganWork;
        }
        if new { WakeResult::CountedPosts } else { WakeResult::Unchanged }
    }

    pub(crate) fn reported_work(&mut self, pane: &mut proto::Pane, turn_serial: u64) -> bool {
        self.posts_generation += 1;
        self.last_post_turn = Some(turn_serial);
        self.posts_for_next_turn.clear();
        let Some(work) = pane.work.as_mut().filter(|work| !work.reported) else { return false };
        work.reported = true;
        true
    }

    /// Whoever asked for the work said, with a post asking no reply, that it needs nothing more,
    /// so it is owed no report. Unlike [`Episodes::reported_work`], the agent itself posted
    /// nothing, so a wake in this turn may still begin work.
    pub(crate) fn excused_work(pane: &mut proto::Pane) -> bool {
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
        // Only the agent's first turn, the one its pane started it with, begins work unprompted.
        // A helper woken by posts it never read has had turns and no work, and its screen can
        // still read a turn nobody prompted, as at a daemon's takeover.
        let first_turn = pane.turn.is_none_or(|turn| turn.by() == By::Chore && turn.number == 1);
        let first_work = first_turn && pane.work.is_none() && !self.restored;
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
        let new_posts = posts.into_iter().filter(|post| !self.posts_used.has(post));
        if by == By::Message {
            self.posts_for_work.extend(new_posts);
        }
        if (first_work && by != By::Message) || by == By::Typed || !self.posts_for_work.is_empty() {
            for post in &self.posts_for_work {
                if self.posts_used.add(post) {
                    self.post_log.changed(post.clone(), true);
                }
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
            if self.posts_used.remove(&post) {
                self.post_log.changed(post, false);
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
    fn what_a_new_state_opens_has_the_states_date_and_nothing_else_does() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane { state_since_ms: Some(20), ..proto::Pane::default() };
        assert_eq!(episodes.opening_at(&pane, 21), 20);
        assert_eq!(episodes.opening_at(&pane, 30), 30, "the state it had before");
        pane.state_since_ms = Some(40);
        assert_eq!(episodes.opening_at(&pane, 41), 40);
        pane.state_since_ms = None;
        assert_eq!(episodes.opening_at(&pane, 50), 50, "a state nobody saw begin");

        pane.state_since_ms = Some(60);
        let saved = episodes.saved(&pane, true);
        let mut adopted = Episodes::handoff(&saved, &mut pane, 0, None, 70);
        assert_eq!(adopted.opening_at(&pane, 71), 71, "a state carried through a handoff");
        let mut restored = Episodes::restore(saved, &mut pane);
        restored.established(&mut pane, 0);
        assert_eq!(restored.opening_at(&pane, 80), 80, "a state carried through a restart");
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
    fn a_restored_pane_needs_a_prompt_to_begin_work() {
        let mut pane = proto::Pane::default();
        let mut episodes = Episodes::restore(Saved::default(), &mut pane);
        assert!(episodes.turn(&mut pane, 1, None, 420));
        assert_eq!(pane.work, None);

        assert!(episodes.turn(&mut pane, 2, Some(TypedBy::Someone), 430));
        assert_eq!(pane.work.unwrap().since_ms, 430);
    }

    #[test]
    fn only_a_live_handoff_writes_the_restore_marker() {
        let mut pane = proto::Pane::default();
        let episodes = Episodes::restore(Saved::default(), &mut pane);
        let mut saved = episodes.saved(&pane, false);
        let checkpoint = serde_json::to_value(&saved).unwrap();
        assert!(checkpoint.get("handoff_restored").is_none());

        episodes.prepare_handoff(&mut saved);
        let handed = serde_json::to_value(&saved).unwrap();
        assert_eq!(handed["handoff_restored"].as_bool(), Some(true));
    }

    #[test]
    fn a_handoff_without_the_restore_marker_allows_first_work() {
        let mut pane = proto::Pane::default();
        let saved: Saved =
            serde_json::from_value(serde_json::json!({ "state": pane.shown_state() as i32 }))
                .expect("an older daemon's episode snapshot has no restore marker");
        let mut episodes = Episodes::handoff(&saved, &mut pane, 0, None, 410);
        assert!(episodes.turn(&mut pane, 1, None, 420));
        assert_eq!(pane.work.unwrap().since_ms, 420);
    }

    #[test]
    fn an_unprompted_turn_after_a_wake_that_began_no_work_begins_none() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        // The helper never read the post that woke it, so the wake counted as no work.
        assert!(episodes.turn(&mut pane, 1, Some(TypedBy::Doorbell), 410));
        assert_eq!(pane.work, None);
        assert!(episodes.turn(&mut pane, 2, None, 420));
        assert_eq!(pane.work, None, "an unprompted turn after the pane's first began work");

        let mut saved = episodes.saved(&pane, true);
        episodes.prepare_handoff(&mut saved);
        let mut handed = Episodes::handoff(&saved, &mut pane, 2, episodes.work_before_turn, 425);
        assert!(handed.turn(&mut pane, 3, None, 430));
        assert_eq!(pane.work, None, "an unprompted turn after a handoff began work");

        assert!(handed.turn(&mut pane, 4, Some(TypedBy::Someone), 440));
        assert_eq!(pane.work.unwrap().since_ms, 440);
    }

    #[test]
    fn a_chore_before_the_first_turn_leaves_it_the_first() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        assert!(episodes.turn(&mut pane, 1, Some(TypedBy::Chore), 410));
        assert!(episodes.turn(&mut pane, 2, None, 420));
        assert_eq!(pane.work.unwrap().since_ms, 420);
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
    fn a_late_wake_can_add_membership_to_work_already_started() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        let before = episodes.turn_and_posts();
        episodes.woken_for(&mut pane, before, [Post { group: "pair".into(), number: 7 }]);
        episodes.turn(&mut pane, 1, Some(TypedBy::Doorbell), 420);
        let work = pane.work;
        let later = Post { group: "another".into(), number: 7 };
        let result = episodes.woken_for(&mut pane, before, [later.clone()]);
        assert!(matches!(result, WakeResult::CountedPosts));
        assert!(episodes.posts_used.has(&later));
        assert_eq!(pane.work, work);
    }

    #[test]
    fn an_older_unused_post_can_begin_work_after_handoff() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        let newer = Post { group: "pair".into(), number: 20 };
        let older = Post { group: "pair".into(), number: 3 };
        episodes.woken_for(&mut pane, (0, 0), [newer.clone()]);
        episodes.turn(&mut pane, 1, Some(TypedBy::Doorbell), 420);
        let first_work = pane.work.unwrap();

        let mut saved = episodes.saved(&pane, true);
        episodes.prepare_handoff(&mut saved);
        let mut handed = Episodes::handoff(&saved, &mut pane, 1, episodes.work_before_turn, 421);
        let before = handed.turn_and_posts();
        handed.turn(&mut pane, 2, Some(TypedBy::Doorbell), 430);
        assert_eq!(pane.work, Some(first_work));

        // The group was read before the wake completed, and the new policy allowed an older post.
        handed.reported_work(&mut pane, 2);
        let result = handed.woken_for(&mut pane, before, [newer, older]);
        assert!(matches!(result, WakeResult::BeganWork));
        let work = pane.work.unwrap();
        assert_eq!((work.number, work.since_ms, work.reported), (first_work.number + 1, 430, true));
    }

    #[test]
    fn a_handoff_keeps_the_posts_a_late_turn_correction_can_retract() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        let post = Post { group: "pair".into(), number: 7 };
        episodes.woken_for(&mut pane, (0, 0), [post.clone()]);

        let mut saved = episodes.saved(&pane, true);
        episodes.prepare_handoff(&mut saved);
        let mut handed = Episodes::handoff(&saved, &mut pane, 0, episodes.work_before_turn, 417);
        handed.turn(&mut pane, 1, Some(TypedBy::Doorbell), 420);
        assert!(handed.posts_used.has(&post));
        assert_eq!(pane.work.unwrap().since_ms, 420);

        let mut saved = handed.saved(&pane, true);
        handed.prepare_handoff(&mut saved);
        let mut successor = Episodes::handoff(&saved, &mut pane, 1, handed.work_before_turn, 422);
        successor.turn(&mut pane, 1, Some(TypedBy::Chore), 425);
        assert!(pane.work.is_none());
        assert!(!successor.posts_used.has(&post));
    }

    #[test]
    fn correcting_a_handed_turn_keeps_earlier_work() {
        let mut episodes = Episodes::default();
        let mut pane = proto::Pane::default();
        episodes.turn(&mut pane, 1, Some(TypedBy::Someone), 420);
        let earlier = pane.work.unwrap();
        episodes.turn(&mut pane, 2, None, 425);
        let turn = pane.turn.unwrap();

        let saved = episodes.saved(&pane, true);
        let mut adopted = Episodes::handoff(&saved, &mut pane, 1, episodes.work_before_turn, 427);
        adopted.turn(&mut pane, 1, Some(TypedBy::Chore), 430);

        assert_eq!(
            pane.turn,
            Some(proto::PaneTurn { by: proto::pane_turn::By::Chore.into(), ..turn })
        );
        assert_eq!(pane.work, Some(earlier));
    }
}
