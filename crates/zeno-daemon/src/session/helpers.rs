use std::collections::{BTreeSet, HashMap, HashSet};

use proto::event::Event as Payload;
use proto::pane_request;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_verbs::{Expect, GuardWord};

use crate::messages::AGENT_TO_COME;
use crate::pane::Pane;

use super::layout::{Target, valid_name};
use super::{HANDING_OVER, Reply, Session, close_facts, is_waiting};

/// Helpers whose parent has closed, each with its orphan episode's number.
pub(crate) type Orphans = BTreeSet<(String, u64)>;

fn orphan_key(helper: &str, orphan: Option<&proto::PaneOrphan>) -> (String, u64) {
    (helper.to_string(), orphan.map_or(0, |orphan| orphan.number))
}

/// The number of the parent's closing that began `orphan`, when it was reported with one.
fn parent_closing(orphan: Option<&proto::PaneOrphan>) -> Option<u64> {
    orphan.map(|orphan| orphan.parent_closing).filter(|closing| *closing != 0)
}

impl Session {
    pub(super) fn active_descendants(&self, pane: &str) -> Vec<proto::close_blocked::Helper> {
        let linked = self.api.linked.pane_records();
        let unreachable = self.api.linked.out_of_reach();
        let mut children = HashMap::<&str, Vec<(&str, &str, bool)>>::new();
        for helper in &self.panes {
            let record = &helper.record;
            let Some(parent) = record.parent.as_deref().filter(|_| !record.parent_closed) else {
                continue;
            };
            let busy = helper.body.terminal().is_some_and(|terminal| {
                terminal.io.discards().is_restarting()
                    || self.awaits_a_restarted_agent(&record.pane)
                    || !record.pending.is_empty()
                    || if record.harness.is_some() {
                        record.rest.is_none()
                    } else {
                        !terminal.has_shell_in_foreground()
                            || terminal.io.screen().program_status.has_running_command()
                    }
            });
            let label = record.name_or_callsign().unwrap_or(&record.pane);
            children.entry(parent).or_default().push((&record.pane, label, busy));
        }
        for (helper, machine) in &linked {
            let Some(parent) = helper.parent.as_deref().filter(|_| helper.orphan.is_none()) else {
                continue;
            };
            let busy = unreachable.contains(machine)
                || helper.rest.is_none()
                || !helper.pending.is_empty();
            let label =
                helper.name.as_deref().or(helper.callsign.as_deref()).unwrap_or(&helper.pane);
            children.entry(parent).or_default().push((&helper.pane, label, busy));
        }
        let mut blockers = Vec::new();
        let mut visit = vec![pane];
        while let Some(parent) = visit.pop() {
            for (helper, label, busy) in children.remove(parent).into_iter().flatten() {
                visit.push(helper);
                if busy {
                    blockers.push(proto::close_blocked::Helper {
                        pane: helper.to_string(),
                        name: label.to_string(),
                    });
                }
            }
        }
        blockers.sort_unstable_by(|a, b| (&a.name, &a.pane).cmp(&(&b.name, &b.pane)));
        blockers
    }

    /// Joins `parent`, open here again, with its helpers here that its close left marked: each
    /// is its helper again, with the quiet it had, and the person is not told of a close that has
    /// been undone.
    pub(super) fn rejoin_helpers(&mut self, parent: &str, reopened_after: Option<u64>) {
        self.linked_reopens_before_orphan.remove(parent);
        self.rejoin_helpers_where(parent, |_, orphan| match parent_closing(orphan) {
            None => true,
            Some(closing) => reopened_after.is_some_and(|after| closing <= after),
        });
    }

    /// [`Self::rejoin_helpers`] for a parent on a linked machine, of exactly `orphans`.
    pub(crate) fn rejoin_orphans(&mut self, parent: &str, orphans: &Orphans) {
        self.rejoin_helpers_where(parent, |helper, orphan| {
            orphans.contains(&orphan_key(helper, orphan))
        });
    }

    /// The helpers of `parent` whose close `reopened_after`, shown in the linked mirror, may have
    /// undone. The mirror lags, so the parent may have closed again since that reopening.
    pub(crate) fn orphans_before(&self, parent: &str, reopened_after: u64) -> Orphans {
        let shown = self.linked_reopens_before_orphan.get(parent);
        let is_new = shown.is_none_or(|shown| reopened_after > *shown);
        let open = self
            .panes
            .iter()
            .filter(|helper| {
                helper.record.parent.as_deref() == Some(parent) && helper.record.parent_closed
            })
            .map(|helper| (&helper.record.pane, helper.record.orphan.as_ref()));
        let closed = self
            .closed
            .iter()
            .filter(|closed| closed.with_parent && closed.pane.parent.as_deref() == Some(parent))
            .map(|closed| (&closed.pane.name, closed.pane.episodes.orphan.as_ref()));
        open.chain(closed)
            .filter(|(_, orphan)| {
                parent_closing(*orphan).map_or(is_new, |closing| closing <= reopened_after)
            })
            .map(|(helper, orphan)| orphan_key(helper, orphan))
            .collect()
    }

    fn rejoin_helpers_where(
        &mut self,
        parent: &str,
        reopened: impl Fn(&str, Option<&proto::PaneOrphan>) -> bool,
    ) {
        let mut rejoined = Vec::new();
        for helper in &mut self.panes {
            if helper.record.parent.as_deref() != Some(parent)
                || !helper.record.parent_closed
                || !reopened(&helper.record.pane, helper.record.orphan.as_ref())
            {
                continue;
            }
            helper.record.parent_closed = false;
            helper.kept_after_parent_closed = false;
            if let Some(quiet) = helper.quiet_before_orphaned.take() {
                helper.record.quiet = quiet;
            }
            rejoined.push(helper.record.clone());
        }
        for record in rejoined {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        let with_it = self.closed.iter().filter(|closed| {
            closed.with_parent
                && !closed.reopening
                && closed.pane.parent.as_deref() == Some(parent)
                && reopened(&closed.pane.name, closed.pane.episodes.orphan.as_ref())
        });
        self.reopens.extend(with_it.map(|closed| closed.pane.name.clone()));
    }

    pub(crate) fn orphaned_by(&mut self) -> BTreeSet<&str> {
        let parents: BTreeSet<_> = self
            .panes
            .iter()
            .filter_map(|pane| pane.record.orphan.as_ref().map(|orphan| orphan.parent.as_str()))
            .chain(
                self.closed
                    .iter()
                    .filter(|closed| closed.with_parent && !closed.reopening)
                    .filter_map(|closed| closed.pane.episodes.orphan.as_ref())
                    .map(|orphan| orphan.parent.as_str()),
            )
            .collect();
        self.linked_reopens_before_orphan.retain(|parent, _| parents.contains(parent.as_str()));
        parents
    }

    /// When `parent`, called `called` as it closed, was the parent of helpers still open here that
    /// are not yet marked, marks each and lets it ask for the person again, and keeps the parent
    /// for the person to be told of (MIP-7, section 6; Fencil: helpers-close-with-maker): they go
    /// on running, and nobody is left
    /// to hear from them. Says whether there were any.
    ///
    /// A daemon that is stopping orphans nothing: its helpers close with their parent, and both
    /// come back from the state file it wrote as it began to stop.
    pub(super) fn orphan(
        &mut self,
        parent: &str,
        called: Option<&str>,
        closing: Option<u64>,
        at_ms: u64,
    ) -> bool {
        if self.stopping {
            return false;
        }
        let mut helpers = Vec::new();
        for index in 0..self.panes.len() {
            let helper = &mut self.panes[index];
            if helper.record.parent.as_deref() != Some(parent) || helper.record.parent_closed {
                continue;
            }
            helper.quiet_before_orphaned = Some(helper.record.quiet);
            let record = &mut helper.record;
            let callsign = record.callsign.as_deref().unwrap_or(&record.pane).to_string();
            helpers.push(callsign);
            record.parent_closed = true;
            record.orphan = Some(helper.episodes.orphan(
                parent.to_string(),
                called.map(str::to_string),
                closing.unwrap_or(0),
                at_ms,
                helper.kept_after_parent_closed,
            ));
            record.quiet = false;
            let record = record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        if helpers.is_empty() {
            return false;
        }
        log::info(
            "daemon.parent.closed",
            fields! { "parent" => parent, "helpers" => helpers.join(",") },
        );
        self.orphaned_helpers = true;
        true
    }

    /// A parent on another machine has closed, as a window saw ([`Self::orphan`]).
    pub(crate) fn parent_closed(
        &mut self,
        closed: &pane_request::MakerClosed,
        last_reopen: Option<u64>,
        now_ms: u64,
    ) -> Reply {
        if self.replacing.is_frozen() {
            return Reply::refused(HANDING_OVER);
        }
        if self.pane_index(&closed.parent).is_some() {
            return Reply::refused(format!(
                "pane {} is open on this daemon, so it has not closed",
                closed.parent
            ));
        }
        let number = closed.number.filter(|number| *number != 0);
        // By this daemon's clock, which times its orphans, not the close's own `at_ms`: that is
        // the parent's daemon's, which may be hours from this one. An unnumbered close's time is
        // all that tells it from another.
        let at_ms = match number {
            Some(_) => now_ms,
            None => now_ms.max(self.last_unnumbered_close_ms + 1),
        };
        if self.orphan(&closed.parent, closed.called.as_deref(), number, at_ms) {
            if number.is_none() {
                self.last_unnumbered_close_ms = at_ms;
            }
            if let Some(number) = last_reopen {
                self.linked_reopens_before_orphan.insert(closed.parent.clone(), number);
            }
            Reply::done()
        } else {
            Reply::already()
        }
    }

    /// Makes a helper here the helper of another pane (`PaneRequest.Adopt`).
    pub(super) fn adopt_helper(&mut self, adopt: pane_request::Adopt) -> Reply {
        let Some(index) = self.pane_index(&adopt.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", adopt.pane));
        };
        if let Err(why) = valid_name("parent", &adopt.parent) {
            return Reply::refused(why);
        }
        let record = &self.panes[index].record;
        let called = record.name_or_callsign().unwrap_or(&adopt.pane).to_string();
        let Some(old) = record.parent.clone() else {
            return Reply::refused(format!(
                "{called} is no helper, so it has no parent to change. `zeno pane new --helper` \
                 makes a helper"
            ));
        };
        if old == adopt.parent {
            return if record.parent_closed {
                Reply::refused(format!(
                    "{called}'s parent {old} has closed; name a pane that is open, or reopen \
                     {old} to take its helpers back"
                ))
            } else {
                Reply::already()
            };
        }
        if let Some(why) = self.adoption_refusal(&adopt.pane, &called, &adopt.parent) {
            return Reply::refused(why);
        }
        let tab = self.tab_of(&adopt.pane).expect("every pane is in a tab");
        let moves = self.holds_helpers_of(tab, &old);
        if moves
            && self.helpers_tab(&adopt.parent).is_none()
            && let Err(refused) = self.free_tab(&adopt.tab)
        {
            return refused;
        }

        let helper = &mut self.panes[index];
        helper.record.parent = Some(adopt.parent.clone());
        if helper.record.parent_closed {
            helper.record.parent_closed = false;
            helper.record.orphan = None;
            helper.kept_after_parent_closed = false;
            if let Some(quiet) = helper.quiet_before_orphaned.take() {
                helper.record.quiet = quiet;
            }
        }
        if moves {
            helper.hidden_from = None;
        }
        let record = helper.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        if moves {
            let left = self.lift(&adopt.pane);
            self.emit(left);
            let label = adopt.label.unwrap_or_default();
            let target = Target::Helpers { parent: adopt.parent.clone(), name: adopt.tab, label };
            self.place(&adopt.pane, target);
        }
        log::info(
            "daemon.helper.adopted",
            fields! { "pane" => adopt.pane, "parent" => adopt.parent, "from" => old },
        );
        Reply::done()
    }

    /// Why `parent` cannot be the parent of `helper`, called `called`, if it cannot: it is a
    /// helper of `helper` here, at any depth, the quick terminal, or a pane that has closed here.
    fn adoption_refusal(&self, helper: &str, called: &str, parent: &str) -> Option<String> {
        if parent == helper {
            return Some("a pane cannot be its own helper".to_string());
        }
        if self.is_quick_terminal(parent) {
            return Some("the quick terminal cannot have helpers".to_string());
        }
        let record = |pane: &str| self.pane_index(pane).map(|index| &self.panes[index].record);
        let parent_called =
            record(parent).and_then(proto::Pane::name_or_callsign).unwrap_or(parent);
        let mut at = parent;
        for _ in 0..self.panes.len() {
            let Some(next) = record(at).and_then(|record| record.parent.as_deref()) else { break };
            if next == helper {
                return Some(format!(
                    "{parent_called} is a helper of {called}, so {called} cannot be its helper"
                ));
            }
            at = next;
        }
        let closed =
            record(parent).is_none() && self.closed.iter().any(|closed| closed.pane.name == parent);
        closed.then(|| {
            format!("{parent_called} has closed, so it cannot take {called} as its helper")
        })
    }

    /// Whether the tab at `index` holds `parent`'s helpers as their own: the tab made for them,
    /// or a hidden tab holding nothing else. Never a tab spanning machines, whose panes elsewhere
    /// this daemon cannot see, and whose tree only a window writes.
    fn holds_helpers_of(&self, index: usize, parent: &str) -> bool {
        let tab = &self.tabs[index];
        if tab.layout.has_foreign() || self.window_float_tab(index) {
            return false;
        }
        tab.helpers_of.as_deref() == Some(parent)
            || (tab.hidden
                && tab.layout.local_members().into_iter().all(|pane| {
                    self.pane_index(pane).is_some_and(|index| {
                        self.panes[index].record.parent.as_deref() == Some(parent)
                    })
                }))
    }

    pub(crate) fn has_reopens(&self) -> bool {
        !self.reopens.is_empty()
    }

    /// The helpers to reopen after their parent, reopened since this was last asked.
    pub(crate) fn take_reopens(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reopens)
    }

    /// Keeps each helper in the tab at `index` whose parent has closed: somebody brought it on
    /// screen, so it is theirs to close, and it no longer closes once idle.
    pub(super) fn keep_shown_helpers(&mut self, index: usize) {
        let shown: HashSet<&str> = self.tabs[index].layout.local_members().into_iter().collect();
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            if pane.record.parent_closed
                && !pane.kept_after_parent_closed
                && shown.contains(pane.record.pane.as_str())
            {
                pane.kept_after_parent_closed = true;
                if let Some(orphan) = &mut pane.record.orphan {
                    orphan.kept = true;
                    changed.push(pane.record.clone());
                }
                log::info("daemon.helper.kept", fields! { "pane" => pane.record.pane });
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Whether `pane` is a helper whose parent has closed and that nobody has taken over, so it
    /// closes once idle.
    pub(crate) fn closes_once_idle(pane: &Pane) -> bool {
        pane.record.parent.is_some() && pane.record.parent_closed && !pane.kept_after_parent_closed
    }

    /// Closes `pane`, a helper the parent watch saw idle since its parent closed, as a person's
    /// close would, so that a reopen brings it back. Checked again here, under the lock the pane
    /// closes with, since the caller checked with the session unlocked: not when a guarded field
    /// of its record has changed, or when it has gone to work, been taken over or adopted
    /// meanwhile. Refused with a guard word, or with the reason `no_pane`, `not_orphan`,
    /// `not_at_rest` or `pane_changed`.
    pub(crate) fn close_with_parent(
        &mut self,
        pane: &str,
        expect: &Expect,
        expected: Option<crate::messages::RestWitness>,
    ) -> Result<(), Result<GuardWord, &'static str>> {
        if self.stopping || self.replacing.is_frozen() {
            return Err(Err("not_at_rest"));
        }
        let Some(index) = self.pane_index(pane) else { return Err(Err("no_pane")) };
        let facts = close_facts(&self.panes[index].record);
        expect.check(&facts).map_err(Ok)?;
        let helper = &self.panes[index];
        let Some(terminal) = helper.body.terminal() else { return Err(Err("no_pane")) };
        let record = &helper.record;
        let at_rest = record.unread_input.is_none()
            && !is_waiting(record.facts.as_ref())
            && !terminal.io.discards().is_restarting()
            && match record.harness {
                Some(_) => record.agent_state() == proto::AgentState::Idle,
                None => terminal.io.since_agent_started() >= AGENT_TO_COME,
            };
        if !Self::closes_once_idle(helper) {
            return Err(Err("not_orphan"));
        }
        if !at_rest {
            return Err(Err("not_at_rest"));
        }
        if let Some(expected) = expected {
            let turn = record.harness.as_ref().map(|_| terminal.io.turn_serial());
            let idle_since_ms = record.harness.as_ref().and(record.idle_since_ms);
            if (idle_since_ms, turn) != (expected.idle_since_ms, expected.turn) {
                return Err(Err("pane_changed"));
            }
        }
        log::info(
            "daemon.helper.closed_with_parent",
            fields! {
                "pane" => pane,
                "parent" => record.parent.as_deref().unwrap_or_default(),
                "agent" => record.harness.as_deref().unwrap_or_default(),
            },
        );
        self.remember_closing(pane, true);
        self.remove(pane, proto::CloseReason::Requested, None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::Resuming;
    use super::super::tests::{adopt_test_pane, scratch, session};
    use super::*;
    use crate::pane::Turns;
    use crate::persist::Tab;
    use crate::pty::Grid;
    use crate::tab_layout::Layout;
    use crate::tree::Node;
    use std::os::fd::OwnedFd;
    use zeno_daemon_proto::Outcome;
    use zeno_verbs::Want;

    #[test]
    fn close_with_parent_checks_expect_guards_under_the_session_lock() {
        use std::os::fd::FromRawFd;

        let dir = scratch("cwm");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both pointers are writable; null arguments select the PTY defaults.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors owned only by this test.
        let (master, _slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let record = proto::Pane {
            pane: "h1".into(),
            parent: Some("m1".into()),
            parent_closed: true,
            harness: Some("claude".into()),
            session: Some("s2".into()),
            agent_state: proto::AgentState::Idle.into(),
            orphan: Some(proto::PaneOrphan {
                parent: "m1".into(),
                number: 2,
                since_ms: 100,
                parent_label: None,
                parent_closing: 2,
                kept: false,
            }),
            ..Default::default()
        };
        let mut session = shared.lock();
        session
            .adopt(
                record,
                Grid::FALLBACK,
                master,
                None,
                b"",
                Resuming {
                    detection: None,
                    program_status_group: None,
                    shell_integrated: false,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: Some("s2"),
                    resume: None,
                    resume_left: None,
                    helper_group: None,
                    gave_way: None,
                    prompt_input: None,
                    crash_resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_parent_closed: false,
                    hidden_from: None,
                    typed: None,
                    delegations: &[],
                    episodes: &crate::episodes::Saved::default(),
                },
            )
            .unwrap();
        session.tabs.push(Tab {
            name: "t1".into(),
            label: proto::Label::default(),
            color: None,
            zoomed: None,
            zoomed_panes: Vec::new(),
            layout: Layout { root: Some(Node::Pane("h1".into())), ..Layout::default() },
            hidden: false,
            helpers_of: Some("m1".into()),
            layout_generation: 0,
            local_float_revision: 0,
        });
        let stale = Expect { session: Some(Want::Is("s1".into())), ..Expect::default() };
        assert_eq!(session.close_with_parent("h1", &stale, None), Err(Ok(GuardWord::Session)));
        assert!(session.runs("h1"), "stale session guard must leave the orphan open");

        let mut stale_orphan = Expect::default();
        stale_orphan
            .episodes
            .insert(zeno_verbs::Episode::Orphan, zeno_verbs::EpisodeWant::Number(1));
        assert_eq!(
            session.close_with_parent("h1", &stale_orphan, None),
            Err(Ok(GuardWord::Orphan))
        );
        assert!(session.runs("h1"), "stale orphan episode guard must leave the orphan open");

        let mut current = Expect { session: Some(Want::Is("s2".into())), ..Expect::default() };
        current.episodes.insert(zeno_verbs::Episode::Orphan, zeno_verbs::EpisodeWant::Number(2));
        assert_eq!(session.close_with_parent("h1", &current, None), Ok(()));
        assert!(!session.runs("h1"), "matching guards close the orphan");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn report_unnumbered_close(session: &mut Session, now_ms: u64) {
        let closed = pane_request::MakerClosed { parent: "m1".into(), ..Default::default() };
        assert_eq!(session.parent_closed(&closed, None, now_ms).outcome, Outcome::Done);
    }

    fn adopt_test_helper(session: &mut Session, pane: &str, tab: &str) -> OwnedFd {
        let slave = adopt_test_pane(session, pane, tab);
        session.panes.last_mut().unwrap().record.parent = Some("m1".into());
        slave
    }

    #[test]
    fn unnumbered_closes_of_a_parent_in_one_millisecond_have_times_of_their_own() {
        let dir = scratch("uclose");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slaves = ["h1", "h2"].map(|pane| adopt_test_helper(&mut session, pane, pane));
        let closed_at_ms = |session: &Session| {
            let orphans = session.panes.iter().map(|pane| pane.record.orphan.as_ref().unwrap());
            let times: BTreeSet<u64> = orphans.map(|orphan| orphan.since_ms).collect();
            assert_eq!(times.len(), 1, "one close has one time: {times:?}");
            times.into_iter().next().unwrap()
        };

        report_unnumbered_close(&mut session, 1_000);
        let first_ms = closed_at_ms(&session);
        session.rejoin_helpers("m1", None);
        report_unnumbered_close(&mut session, 1_000);
        assert_ne!(first_ms, closed_at_ms(&session));
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reopening_reclaims_only_the_orphans_it_was_asked_about() {
        let dir = scratch("uorphan");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _before = adopt_test_helper(&mut session, "h1", "t1");
        report_unnumbered_close(&mut session, 1_000);
        let asked = session.orphans_before("m1", 1);
        let _after = adopt_test_helper(&mut session, "h2", "t2");
        report_unnumbered_close(&mut session, 2_000);

        session.rejoin_orphans("m1", &asked);
        let orphans: Vec<bool> =
            session.panes.iter().map(|pane| pane.record.parent_closed).collect();
        assert_eq!(orphans, [false, true], "h2's parent closed after the ask");
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }
}
