//! What the session tells the schedules about its panes and itself (`crate::schedules`).

use std::ffi::OsString;
use std::path::PathBuf;

use muster_core::pane_address::{self, Address, Candidate};
use muster_lua::host::{Decoration, DecorationKind, Tone};

use super::Session;
use crate::spawn;

/// The name a schedule's badge is drawn under, where a plugin's is drawn under the plugin's.
/// A plugin's name holds no dot, so no plugin can take this one or clear what is drawn under it.
const BADGE_OWNER: &str = "muster.schedule";
const BADGE_KEY: &str = "next";

/// What a scheduled command is started with, besides its own record.
#[derive(Debug, Clone)]
pub(crate) struct RunPlaces {
    /// The daemon's program, which a run is started through. The link beside the socket where
    /// there is one, so that a run started after a handoff uses the daemon serving then.
    pub(crate) runner: Option<PathBuf>,
    pub(crate) inherited: Vec<(OsString, OsString)>,
    /// Directories put first on the command's `PATH`, so that it finds `muster`.
    pub(crate) bins: Vec<PathBuf>,
    pub(crate) reachable: spawn::Reachable,
    pub(crate) home: PathBuf,
}

/// Where a pane a schedule belongs to stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneStanding {
    Open {
        name: String,
        callsign: String,
    },
    /// Closed and still reopenable, or not yet brought back by a daemon that is starting.
    Closed,
    /// Nothing can bring it back.
    Gone,
}

impl Session {
    pub(crate) fn run_places(&self) -> RunPlaces {
        let muster_home =
            muster_daemon_proto::install::muster_home(|name| std::env::var(name).ok());
        let bins = muster_home.map(|home| home.join("bin")).into_iter().chain([self.data.bin()]);
        RunPlaces {
            runner: self.reachable.daemon.clone().or_else(|| self.executable.clone()),
            inherited: self.inherited.clone(),
            bins: bins.collect(),
            reachable: self.reachable.clone(),
            home: self.home.clone(),
        }
    }

    pub(crate) fn pane_standing(&self, pane: &str) -> PaneStanding {
        if let Some(index) = self.pane_index(pane) {
            let record = &self.panes[index].record;
            return PaneStanding::Open {
                name: record.name_or_callsign().unwrap_or(pane).to_string(),
                callsign: record.callsign.clone().unwrap_or_default(),
            };
        }
        let reopenable = self.closed.iter().any(|closed| closed.pane.name == pane);
        // A daemon that is starting has yet to bring its panes back, and one that is stopping
        // has closed them all to bring back next time.
        if reopenable || self.restoring || self.stopping {
            PaneStanding::Closed
        } else {
            PaneStanding::Gone
        }
    }

    /// The id of the open pane somebody called `typed`: its id, its name or its callsign.
    pub(crate) fn open_pane_called(&self, typed: &str) -> Result<String, String> {
        let candidates: Vec<Candidate<'_>> = self
            .panes
            .iter()
            .map(|pane| Candidate {
                pane: &pane.record.pane,
                name: pane.record.name_or_callsign(),
                callsign: pane.record.callsign.as_deref(),
                machine: "local",
                former: &pane.record.former_names,
            })
            .collect();
        let id = match pane_address::resolve(typed, &candidates) {
            Address::Pane(id) => id,
            Address::AsTyped => typed.to_string(),
            Address::Ambiguous(why) | Address::Renamed(why) => return Err(why),
        };
        if self.pane_index(&id).is_some() {
            Ok(id)
        } else {
            Err(format!("this daemon has no open pane called {typed}"))
        }
    }

    /// Draws or clears the badge that says when a pane's next schedule is due. False when the
    /// pane is not open to draw on.
    pub(crate) fn set_schedule_badge(&mut self, pane: &str, text: Option<&str>) -> bool {
        let decoration = text.map(|text| Decoration {
            kind: DecorationKind::Badge,
            text: text.to_string(),
            tone: Tone::Info,
            progress_percent: None,
            color: None,
        });
        self.set_decoration(BADGE_OWNER, pane, BADGE_KEY.to_string(), decoration, None).is_ok()
    }

    /// The schedule badge each open pane shows now, by pane.
    pub(crate) fn schedule_badges(&self) -> std::collections::HashMap<String, String> {
        self.panes
            .iter()
            .filter_map(|pane| {
                let badge = pane
                    .record
                    .decorations
                    .iter()
                    .find(|held| held.plugin == BADGE_OWNER && held.key == BADGE_KEY)?;
                Some((pane.record.pane.clone(), badge.text.clone()))
            })
            .collect()
    }

    /// A pane nothing can bring back: whatever is kept for it goes.
    pub(super) fn forget_pane(&mut self, pane: &str) {
        self.plugins.forgotten(pane);
        self.schedules.forgotten(pane);
        self.publish(muster_api::Topic::Panes, || {
            muster_api::event::Event::PaneForgotten(muster_api::PaneForgotten {
                pane: pane.to_string(),
            })
        });
    }
}
