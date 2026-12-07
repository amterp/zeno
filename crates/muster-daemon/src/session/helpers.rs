use std::collections::{BTreeSet, HashSet};

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto as proto;
use muster_verbs::{Expect, GuardWord};
use proto::event::Event as Payload;
use proto::pane_request;

use crate::messages::agent_to_come;
use crate::pane::Pane;

use super::{HANDING_OVER, Replacing, Reply, Session, close_facts, is_waiting};

/// Helpers whose maker has closed, each with its orphan episode's number.
pub(crate) type Orphans = BTreeSet<(String, u64)>;

fn orphan_key(helper: &str, orphan: Option<&proto::PaneOrphan>) -> (String, u64) {
    (helper.to_string(), orphan.map_or(0, |orphan| orphan.number))
}

/// The number of the maker's closing that began `orphan`, when it was reported with one.
fn maker_closing(orphan: Option<&proto::PaneOrphan>) -> Option<u64> {
    orphan.map(|orphan| orphan.maker_closing).filter(|closing| *closing != 0)
}

impl Session {
    /// Joins `maker`, open here again, with its helpers here that its close left marked: each
    /// is its helper again, with the quiet it had, and the person is not told of a close that has
    /// been undone.
    pub(super) fn adopt_helpers(&mut self, maker: &str, reopened_after: Option<u64>) {
        self.linked_reopens_before_orphan.remove(maker);
        self.adopt_helpers_where(maker, |_, orphan| match maker_closing(orphan) {
            None => true,
            Some(closing) => reopened_after.is_some_and(|after| closing <= after),
        });
    }

    /// [`Self::adopt_helpers`] for a maker on a linked machine, of exactly `orphans`.
    pub(crate) fn adopt_orphans(&mut self, maker: &str, orphans: &Orphans) {
        self.adopt_helpers_where(maker, |helper, orphan| {
            orphans.contains(&orphan_key(helper, orphan))
        });
    }

    /// The helpers of `maker` whose close `reopened_after`, shown in the linked mirror, may have
    /// undone. The mirror lags, so the maker may have closed again since that reopening.
    pub(crate) fn orphans_before(&self, maker: &str, reopened_after: u64) -> Orphans {
        let shown = self.linked_reopens_before_orphan.get(maker);
        let is_new = shown.is_none_or(|shown| reopened_after > *shown);
        let open = self
            .panes
            .iter()
            .filter(|helper| {
                helper.record.maker.as_deref() == Some(maker) && helper.record.maker_closed
            })
            .map(|helper| (&helper.record.pane, helper.record.orphan.as_ref()));
        let closed = self
            .closed
            .iter()
            .filter(|closed| closed.with_maker && closed.pane.maker.as_deref() == Some(maker))
            .map(|closed| (&closed.pane.name, closed.pane.episodes.orphan.as_ref()));
        open.chain(closed)
            .filter(|(_, orphan)| {
                maker_closing(*orphan).map_or(is_new, |closing| closing <= reopened_after)
            })
            .map(|(helper, orphan)| orphan_key(helper, orphan))
            .collect()
    }

    fn adopt_helpers_where(
        &mut self,
        maker: &str,
        reopened: impl Fn(&str, Option<&proto::PaneOrphan>) -> bool,
    ) {
        let mut adopted = Vec::new();
        for helper in &mut self.panes {
            if helper.record.maker.as_deref() != Some(maker)
                || !helper.record.maker_closed
                || !reopened(&helper.record.pane, helper.record.orphan.as_ref())
            {
                continue;
            }
            helper.record.maker_closed = false;
            helper.kept_after_maker_closed = false;
            if let Some(quiet) = helper.quiet_before_orphaned.take() {
                helper.record.quiet = quiet;
            }
            adopted.push(helper.record.clone());
        }
        for record in adopted {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        let with_it = self.closed.iter().filter(|closed| {
            closed.with_maker
                && !closed.reopening
                && closed.pane.maker.as_deref() == Some(maker)
                && reopened(&closed.pane.name, closed.pane.episodes.orphan.as_ref())
        });
        self.reopens.extend(with_it.map(|closed| closed.pane.name.clone()));
    }

    pub(crate) fn orphaned_by(&mut self) -> BTreeSet<&str> {
        let makers: BTreeSet<_> = self
            .panes
            .iter()
            .filter_map(|pane| pane.record.orphan.as_ref().map(|orphan| orphan.maker.as_str()))
            .chain(
                self.closed
                    .iter()
                    .filter(|closed| closed.with_maker && !closed.reopening)
                    .filter_map(|closed| closed.pane.episodes.orphan.as_ref())
                    .map(|orphan| orphan.maker.as_str()),
            )
            .collect();
        self.linked_reopens_before_orphan.retain(|maker, _| makers.contains(maker.as_str()));
        makers
    }

    /// When `maker`, called `called` as it closed, was the maker of helpers still open here that
    /// are not yet marked, marks each and lets it ask for the person again, and keeps the maker
    /// for the person to be told of (MIP-7, section 6): they go on running, and nobody is left
    /// to hear from them. Says whether there were any.
    ///
    /// A daemon that is stopping orphans nothing: its helpers close with their maker, and both
    /// come back from the state file it wrote as it began to stop.
    pub(super) fn orphan(
        &mut self,
        maker: &str,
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
            if helper.record.maker.as_deref() != Some(maker) || helper.record.maker_closed {
                continue;
            }
            helper.quiet_before_orphaned = Some(helper.record.quiet);
            let record = &mut helper.record;
            let callsign = record.callsign.as_deref().unwrap_or(&record.pane).to_string();
            helpers.push(callsign);
            record.maker_closed = true;
            record.orphan = Some(helper.episodes.orphan(
                maker.to_string(),
                called.map(str::to_string),
                closing.unwrap_or(0),
                at_ms,
                helper.kept_after_maker_closed,
            ));
            record.quiet = false;
            let record = record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        if helpers.is_empty() {
            return false;
        }
        log::info(
            "daemon.maker.closed",
            fields! { "maker" => maker, "helpers" => helpers.join(",") },
        );
        self.orphaned_helpers = true;
        true
    }

    /// A maker on another machine has closed, as a window saw ([`Self::orphan`]).
    pub(crate) fn maker_closed(
        &mut self,
        closed: &pane_request::MakerClosed,
        last_reopen: Option<u64>,
        now_ms: u64,
    ) -> Reply {
        if self.replacing != Replacing::No {
            return Reply::refused(HANDING_OVER);
        }
        if self.pane_index(&closed.maker).is_some() {
            return Reply::refused(format!(
                "pane {} is open on this daemon, so it has not closed",
                closed.maker
            ));
        }
        let number = closed.number.filter(|number| *number != 0);
        // Its time is all that tells an unnumbered close from another.
        let at_ms = match number {
            Some(_) => closed.at_ms.unwrap_or(now_ms),
            None => now_ms.max(self.last_unnumbered_close_ms + 1),
        };
        if self.orphan(&closed.maker, closed.called.as_deref(), number, at_ms) {
            if number.is_none() {
                self.last_unnumbered_close_ms = at_ms;
            }
            if let Some(number) = last_reopen {
                self.linked_reopens_before_orphan.insert(closed.maker.clone(), number);
            }
            Reply::done()
        } else {
            Reply::already()
        }
    }

    /// The helpers to reopen after their maker, reopened since this was last asked.
    pub(crate) fn take_reopens(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reopens)
    }

    /// Keeps each helper in the tab at `index` whose maker has closed: somebody brought it on
    /// screen, so it is theirs to close, and it no longer closes once idle.
    pub(super) fn keep_shown_helpers(&mut self, index: usize) {
        let shown: HashSet<&str> = self.tabs[index].layout.local_members().into_iter().collect();
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            if pane.record.maker_closed
                && !pane.kept_after_maker_closed
                && shown.contains(pane.record.pane.as_str())
            {
                pane.kept_after_maker_closed = true;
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

    /// Whether `pane` is a helper whose maker has closed and that nobody has taken over, so it
    /// closes once idle.
    pub(crate) fn closes_once_idle(pane: &Pane) -> bool {
        pane.record.maker.is_some() && pane.record.maker_closed && !pane.kept_after_maker_closed
    }

    /// Closes `pane`, a helper the maker watch saw idle since its maker closed, as a person's
    /// close would, so that a reopen brings it back. Checked again here, under the lock the pane
    /// closes with, since the caller checked with the session unlocked: not when a guarded field
    /// of its record has changed, or when it has gone to work, been taken over or adopted
    /// meanwhile. Refused with a guard word, or with the reason `no_pane`, `not_orphan`,
    /// `not_at_rest` or `pane_changed`.
    pub(crate) fn close_with_maker(
        &mut self,
        pane: &str,
        expect: &Expect,
        expected: Option<crate::messages::RestWitness>,
    ) -> Result<(), Result<GuardWord, &'static str>> {
        if self.stopping || self.replacing != Replacing::No {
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
                None => terminal.io.since_agent_started() >= agent_to_come(),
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
            "daemon.helper.closed_with_maker",
            fields! {
                "pane" => pane,
                "maker" => record.maker.as_deref().unwrap_or_default(),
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
    use muster_daemon_proto::Outcome;
    use muster_verbs::Want;
    use std::os::fd::OwnedFd;

    #[test]
    fn close_with_maker_checks_expect_guards_under_the_session_lock() {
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
            maker: Some("m1".into()),
            maker_closed: true,
            harness: Some("claude".into()),
            session: Some("s2".into()),
            agent_state: proto::AgentState::Idle.into(),
            orphan: Some(proto::PaneOrphan {
                maker: "m1".into(),
                number: 2,
                since_ms: 100,
                maker_label: None,
                maker_closing: 2,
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
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: Some("s2"),
                    resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_maker_closed: false,
                    hidden_from: None,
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
            layout: Layout { root: Some(Node::Pane("h1".into())), ..Layout::default() },
            hidden: false,
            helpers_of: Some("m1".into()),
            layout_generation: 0,
            local_float_revision: 0,
        });
        let stale = Expect { session: Some(Want::Is("s1".into())), ..Expect::default() };
        assert_eq!(session.close_with_maker("h1", &stale, None), Err(Ok(GuardWord::Session)));
        assert!(session.runs("h1"), "stale session guard must leave the orphan open");

        let mut stale_orphan = Expect::default();
        stale_orphan
            .episodes
            .insert(muster_verbs::Episode::Orphan, muster_verbs::EpisodeWant::Number(1));
        assert_eq!(session.close_with_maker("h1", &stale_orphan, None), Err(Ok(GuardWord::Orphan)));
        assert!(session.runs("h1"), "stale orphan episode guard must leave the orphan open");

        let mut current = Expect { session: Some(Want::Is("s2".into())), ..Expect::default() };
        current
            .episodes
            .insert(muster_verbs::Episode::Orphan, muster_verbs::EpisodeWant::Number(2));
        assert_eq!(session.close_with_maker("h1", &current, None), Ok(()));
        assert!(!session.runs("h1"), "matching guards close the orphan");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn report_unnumbered_close(session: &mut Session, now_ms: u64) {
        let closed = pane_request::MakerClosed { maker: "m1".into(), ..Default::default() };
        assert_eq!(session.maker_closed(&closed, None, now_ms).outcome, Outcome::Done);
    }

    fn adopt_test_helper(session: &mut Session, pane: &str, tab: &str) -> OwnedFd {
        let slave = adopt_test_pane(session, pane, tab);
        session.panes.last_mut().unwrap().record.maker = Some("m1".into());
        slave
    }

    #[test]
    fn unnumbered_closes_of_a_maker_in_one_millisecond_have_times_of_their_own() {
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
        session.adopt_helpers("m1", None);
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

        session.adopt_orphans("m1", &asked);
        let orphans: Vec<bool> =
            session.panes.iter().map(|pane| pane.record.maker_closed).collect();
        assert_eq!(orphans, [false, true], "h2's maker closed after the ask");
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }
}
