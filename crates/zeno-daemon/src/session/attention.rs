use proto::event::Event as Payload;
use zeno_core::helpers::ParentHearing;
use zeno_daemon_proto as proto;

use crate::attention;
use crate::clock::{self, Moment};
use crate::messages::{Block, BlockNotice, BlockNoticeClaim};

use super::{Refused, Reply, Session};

impl Session {
    /// Takes what a window attending this daemon says of the person at the desk.
    pub(super) fn report_presence(
        &mut self,
        connection: u64,
        report: &proto::ReportPresence,
    ) -> Reply {
        if !self.attending.contains(&connection) {
            return Reply::refused(
                "only a window attending this daemon reports the human's presence, and this \
                 connection did not subscribe as attending, so the report was not taken: \
                 subscribe with `attends` first",
            );
        }
        self.attention.report(connection, report, clock::now());
        self.tell_presence();
        Reply::done()
    }

    /// Takes which panes the windows of an app show.
    pub(super) fn panes_on_screen(
        &mut self,
        connection: u64,
        shown: proto::PanesOnScreen,
    ) -> Reply {
        if !self.runs_core_actions.contains(&connection) {
            return Reply::refused(
                "only an app says which panes are on screen, and this connection did not \
                 subscribe as one, so nothing was taken: subscribe with `runs_core_actions` first",
            );
        }
        self.panes_on_screen.insert(connection, shown.panes.into_iter().collect());
        self.tell_on_screen();
        Reply::done()
    }

    /// Whether a window of some app shows the pane.
    pub(super) fn is_on_screen(&self, pane: &str) -> bool {
        self.runs_core_actions
            .iter()
            .any(|app| self.panes_on_screen.get(app).is_none_or(|panes| panes.contains(pane)))
    }

    /// Tells every pane's type whether a window shows it.
    pub(super) fn tell_on_screen(&self) {
        for pane in &self.panes {
            if let Some(view) = &pane.view {
                view.on_screen(self.is_on_screen(&pane.record.pane));
            }
        }
    }

    pub(super) fn shown(&mut self, shown: proto::Shown) -> Reply {
        if shown.about.is_none() {
            return Reply::refused("a Shown names neither a pane nor a group, so it says nothing");
        }
        self.emit(Payload::Shown(shown));
        Reply::done()
    }

    /// Lets go of presence reports that have run out by `now`, telling the subscribers if that
    /// changed anything, and says when the next one will.
    pub(crate) fn expire_presence(&mut self, now: Moment) -> Option<Moment> {
        let next = self.attention.expire(now);
        self.tell_presence();
        next
    }

    /// Tells the subscribers the human's presence, when it changed.
    pub(super) fn tell_presence(&mut self) {
        self.tell_presence_as(self.attended());
    }

    pub(super) fn tell_presence_as(&mut self, attended: bool) {
        if let Some(presence) = self.attention.presence_changed(attended, clock::now()) {
            self.presence_changed = true;
            self.emit(Payload::Presence(presence));
        }
    }

    /// Works out again what `pane` asks of the human, and each helper it made, since a parent's
    /// agent coming or going decides whether they ask; and tells the subscribers what changed.
    pub(super) fn reconsider_asking(&mut self, pane: &str) {
        let helpers = self
            .panes
            .iter()
            .filter(|helper| helper.record.parent.as_deref() == Some(pane))
            .map(|helper| helper.record.pane.clone());
        let panes: Vec<String> = std::iter::once(pane.to_string()).chain(helpers).collect();
        self.reconsider_each(panes);
    }

    /// Works out again what each of `panes` asks of the human, and tells the subscribers what
    /// changed.
    pub(super) fn reconsider_each(&mut self, panes: Vec<String>) {
        for pane in panes {
            let (now, answering) = self.pane_index(&pane).map_or((None, false), |index| {
                let held = &self.panes[index];
                (
                    attention::asking(&held.record, self.parent_hearing(&held.record)),
                    held.body.terminal().is_some_and(|terminal| terminal.answering),
                )
            });
            // A key typed at a dialog may not have answered it, and a dialog that ignored it is
            // still the one that asked: it goes on asking, as one spell, until the screen shows
            // what came of the key.
            if now.is_none() && answering {
                continue;
            }
            if let Some(changed) = self.attention.ask(&pane, now) {
                self.emit(Payload::Asking(changed));
            }
        }
    }

    /// Whether the parent of `record`'s pane can hear from it: a parent here while it holds an
    /// agent. A parent on another machine is taken not to, since this daemon cannot see whether its
    /// pane holds an agent; of the two ways to be wrong, a helper asking needlessly only asks the
    /// person to look.
    fn parent_hearing(&self, record: &proto::Pane) -> ParentHearing {
        let Some(parent) = record.parent.as_deref().filter(|_| !record.parent_closed) else {
            return ParentHearing::None;
        };
        let heard = self.pane_index(parent).is_some_and(|index| {
            self.panes[index].record.harness.as_deref().is_some_and(|agent| !agent.is_empty())
        });
        if heard { ParentHearing::Hears } else { ParentHearing::CannotHear }
    }

    /// Whether a window is attending, which is what wakes the human (MIP-4, section 10; Fencil:
    /// messaging-human-participant-and-home).
    pub(crate) fn attended(&self) -> bool {
        self.subscribers.iter().any(|subscriber| self.attending.contains(&subscriber.id))
    }

    /// The panes asking for the human, and the human's presence, now.
    pub(crate) fn attention_now(&self) -> (Vec<proto::Asking>, proto::Presence) {
        let now = clock::now();
        (self.attention.asking(), self.attention.presence(self.attended(), now))
    }

    /// Tells the windows what now waits for the human, as the message service decided it at
    /// `order`. A group whose count is 0 has nothing waiting any more.
    pub(crate) fn tell_human(&mut self, order: u64, notices: Vec<proto::msg_answer::Notice>) {
        for notice in notices {
            let told = self.human.get(&notice.group);
            let unchanged = match told {
                Some((at, told)) => *at > order || *told == notice,
                // A group the human just joined is news with nothing waiting in it; one they
                // were never heard of in is not.
                None => notice.count == 0 && !notice.member,
            };
            if unchanged {
                continue;
            }
            // A group with nothing waiting stays, with its order, so that an older notice
            // arriving late is still known to be older.
            self.human.insert(notice.group.clone(), (order, notice.clone()));
            self.emit(Payload::HumanNotice(notice));
        }
    }

    /// Whether nothing about `pane` may interrupt the person: it is quiet, and no helper, whose
    /// notices the person still gets.
    pub(crate) fn keeps_from_person(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some_and(|index| {
            let record = &self.panes[index].record;
            record.quiet && record.parent.is_none()
        })
    }

    /// Claims a dialog's notice until the post answers.
    pub(crate) fn claim_person_notice(
        &mut self,
        pane: &str,
        block: Option<u64>,
    ) -> Result<Option<BlockNoticeClaim>, Refused> {
        let index = self.terminal_index(pane).map_err(|reply| Refused::of("no_pane", reply))?;
        let record = &self.panes[index].record;
        if self.keeps_from_person(pane) {
            return Err(Refused::said(
                "quiet",
                format!("quiet: pane {pane} is quiet, so nothing about it interrupts the person"),
            ));
        }
        let Some(number) = block else { return Ok(None) };
        let at_block = record.block.is_some_and(|block| block.number == number);
        let Some(dialog) = self.panes[index].dialog().filter(|_| at_block) else {
            return Err(Refused::said(
                "block_changed",
                format!("block_changed: pane {pane} is no longer at the dialog it reached then"),
            ));
        };
        let pane_serial = self.panes[index].serial;
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        match dialog.notice {
            BlockNotice::Posted => Err(Refused::said(
                "already_told",
                format!("already_told: the person was told of pane {pane}'s dialog already"),
            )),
            BlockNotice::Pending(_) => Err(Refused::said(
                "busy",
                format!("busy: pane {pane}'s dialog notice is waiting for its group's home"),
            )),
            BlockNotice::Unsent => {
                let claim = BlockNoticeClaim { pane_serial, block_number: number };
                terminal.block = Some(Block { notice: BlockNotice::Pending(claim), ..dialog });
                Ok(Some(claim))
            }
        }
    }

    /// Records the answer to the post that claimed this dialog.
    pub(crate) fn finish_person_notice(
        &mut self,
        pane: &str,
        claim: BlockNoticeClaim,
        posted: bool,
    ) {
        if let Some(terminal) = self.terminal_mut(pane)
            && let Some(block) = &mut terminal.block
            && block.notice == BlockNotice::Pending(claim)
        {
            block.notice = if posted { BlockNotice::Posted } else { BlockNotice::Unsent };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{adopt_test_pane, scratch, session};
    use super::*;

    #[test]
    fn a_dialog_reply_cannot_settle_a_new_pane_with_the_same_id() {
        let dir = scratch("dialog-notice");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let open_at_dialog = |session: &mut Session, tab| {
            let slave = adopt_test_pane(session, "p1", tab);
            let pane = session.panes.last_mut().unwrap();
            pane.record.agent_state = proto::AgentState::Blocked.into();
            pane.episodes.block(&mut pane.record, true, true, 1_000);
            pane.body.terminal_mut().unwrap().block =
                Some(Block { since_ms: 1_000, notice: BlockNotice::Unsent });
            assert_eq!(pane.record.block.unwrap().number, 1);
            slave
        };
        let _first_pane = open_at_dialog(&mut session, "t1");
        let first = session.claim_person_notice("p1", Some(1)).unwrap().unwrap();
        session.remove("p1", proto::CloseReason::Requested, None);
        let _next_pane = open_at_dialog(&mut session, "t2");
        let next = session.claim_person_notice("p1", Some(1)).unwrap().unwrap();

        session.finish_person_notice("p1", first, true);
        assert_eq!(session.claim_person_notice("p1", Some(1)).unwrap_err().word, "busy");
        session.finish_person_notice("p1", next, false);
        assert!(session.claim_person_notice("p1", Some(1)).unwrap().is_some());
    }
}
