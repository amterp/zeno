//! A pane floating over a workstation's window, as the daemon that runs the pane keeps it
//! (`proto::WindowFloat`, and `zeno_core::window_float` for the rules between the two daemons).
//!
//! Every pane is in a tab, so such a pane is alone in a hidden tab of its own, as a hidden pane
//! is, and the record says it floats. It is not a hidden pane: [`Session::hidden`] says so to
//! everything here that asks.

use proto::event::Event as Payload;
use proto::pane_request;
use proto::window_float_request::{Ask, Float, Release, Then};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;

use super::layout::valid_name;
use super::{Reply, Session};
use crate::tree::Node;

impl Session {
    pub(super) fn is_window_float(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some_and(|index| self.panes[index].record.window_float.is_some())
    }

    /// Whether the tab at `index` is the one a pane floating over a window is alone in.
    pub(super) fn window_float_tab(&self, index: usize) -> bool {
        self.tabs[index].layout.local_members().into_iter().any(|pane| self.is_window_float(pane))
    }

    /// Whether the tab at `index` is already what a pane floating over a window is kept in: a
    /// hidden tab made for nobody's helpers, with `pane` as its one tile. A helper alone in its
    /// parent's helpers tab is not, and the next helper made would join it there.
    fn holds_only_a_float(&self, index: usize, pane: &str) -> bool {
        let tab = &self.tabs[index];
        tab.hidden
            && tab.helpers_of.is_none()
            && tab.layout.floating.is_empty()
            && matches!(&tab.layout.root, Some(Node::Pane(held)) if held == pane)
    }

    pub(super) fn window_float(&mut self, asked: proto::WindowFloatRequest) -> Reply {
        match asked.ask {
            Some(Ask::Float(float)) => self.float_over_window(float),
            Some(Ask::Release(release)) => self.release_window_float(&release),
            None => Reply::unsupported(),
        }
    }

    pub(super) fn float_over_window(&mut self, float: Float) -> Reply {
        let (Some(index), Some(tab)) = (self.pane_index(&float.pane), self.tab_of(&float.pane))
        else {
            return Reply::not_there(format!("no pane {} on this daemon", float.pane));
        };
        if self.panes[index].record.quick_terminal {
            return Reply::refused("the quick terminal has its own panel");
        }
        if float.workstation_daemon.is_empty() {
            return Reply::refused("the request does not say whose window the pane floats over");
        }
        if let Err(why) = valid_name("window", &float.window_id) {
            return Reply::refused(why);
        }
        let record = &self.panes[index].record;
        let asked = proto::WindowFloat {
            workstation_daemon: float.workstation_daemon,
            window_id: float.window_id,
            rev: float.rev,
        };
        if record.window_float.as_ref() == Some(&asked) {
            return Reply::already();
        }
        if float.rev <= record.window_float_rev {
            return Reply::refused(format!(
                "pane {} was placed at revision {}, after the {} this request was made at",
                float.pane, record.window_float_rev, float.rev
            ));
        }
        let was = record.window_float.clone();
        // Marked, and told, before it moves: a window that heard of the pane leaving its tab first
        // would take it for closed or hidden and end its bridge.
        self.mark_window_float(index, Some(asked.clone()), asked.rev);
        if !self.holds_only_a_float(tab, &float.pane) {
            self.tell_window_float(&float.pane);
            let moved = self.relocate(
                pane_request::Move {
                    pane: float.pane.clone(),
                    placement: Some(hidden_tab_of_its_own()),
                },
                true,
            );
            if moved.outcome != proto::Outcome::Done {
                let rev =
                    was.as_ref().map_or(self.panes[index].record.window_float_rev, |was| was.rev);
                self.mark_window_float(index, was, rev);
                self.tell_window_float(&float.pane);
                return moved;
            }
        }
        self.tell_window_float(&float.pane);
        self.settle_window_floats_and_save();
        log::info(
            "daemon.pane.floats_over_window",
            fields! { "pane" => float.pane, "window" => asked.window_id, "rev" => asked.rev },
        );
        Reply::done()
    }

    fn release_window_float(&mut self, release: &Release) -> Reply {
        let Some(index) = self.pane_index(&release.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", release.pane));
        };
        let record = &self.panes[index].record;
        if record.window_float.is_none() {
            return Reply::already();
        }
        if release.rev < record.window_float_rev {
            return Reply::refused(format!(
                "pane {} was placed at revision {}, after the {} this request was made at",
                release.pane, record.window_float_rev, release.rev
            ));
        }
        if release.then() == Then::ShowBack {
            // Showing its tab stops it floating first.
            return self.show_pane(&release.pane);
        }
        self.leave_window_float(&release.pane);
        Reply::done()
    }

    /// Has `pane` float over no window, when it floats over one: a request is about to place it
    /// somewhere, or it is to stay where it is as a hidden pane. Its rev rises, so that the
    /// workstation's entry for it is the older decision.
    pub(super) fn leave_window_float(&mut self, pane: &str) {
        if self.clear_window_float(pane) {
            self.settle_window_floats_and_save();
        }
    }

    pub(super) fn clear_window_float(&mut self, pane: &str) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        if self.panes[index].record.window_float.is_none() {
            return false;
        }
        let rev = self.panes[index].record.window_float_rev + 1;
        self.mark_window_float(index, None, rev);
        self.tell_window_float(pane);
        log::info("daemon.pane.left_window", fields! { "pane" => pane, "rev" => rev });
        true
    }

    fn mark_window_float(&mut self, index: usize, float: Option<proto::WindowFloat>, rev: u64) {
        let record = &mut self.panes[index].record;
        record.window_float = float;
        record.window_float_rev = rev;
    }

    fn tell_window_float(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let record = self.panes[index].record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.persister.changed();
    }
}

pub(super) fn hidden_tab_of_its_own() -> proto::Placement {
    proto::Placement {
        r#where: Some(proto::placement::Where::NewTab(proto::placement::NewTab {
            floating: None,
            tab: Minter::new(Mint::Drawn).tab().to_string(),
            label: Some(proto::Label::default()),
            hidden: true,
        })),
    }
}
