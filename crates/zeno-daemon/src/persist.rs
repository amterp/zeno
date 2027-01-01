//! What a daemon restart needs, kept on disk (MIP-3 section 2, Fencil:
//! daemon-state-file-persistence): the shape of every tab, whether it
//! is hidden and the parent it was made for the helpers of, each pane's name, directory, whether it
//! is quiet, its parent and whether that has closed, the command that starts its agent's session
//! again, and the settings an app last gave. Never a title, an agent's state or facts, or whether
//! a process is alive: those are observations, and a restarted daemon observes them afresh. The
//! resume command is not one: it is built from the session id the agent's harness reported and
//! the arguments the agent was started with, both of which a restarted daemon could never learn.
//! A pane's scrollback is an observation that is kept all the same, in files of its own
//! ([`crate::scrollback`]) and never in this one: what a program printed cannot be asked for
//! again.
//!
//! One JSON file beside the daemon's socket, written whole to a temporary file, synced and
//! renamed over the last, so a crash at any point leaves either the old file or the new one. The
//! write happens on a thread of its own, a second after the first change it covers, with the
//! session locked only long enough to copy the state out.
//!
//! **The format outlives the code that wrote it**, so changing it follows rules, and
//! `tests/fixtures/state-v1.json` holds this code to them:
//! - A field is added only with `#[serde(default)]`, so a file written before it existed still
//!   reads. A field every file has is required, and its absence means a damaged file.
//! - A field is never renamed or retyped. The settings are the protocol's own messages, keyed by
//!   their field names, so renaming a `Settings` field - which the protocol allows - needs a
//!   `#[serde(alias)]` naming the old one, added in `zeno-daemon-proto/build.rs`. The
//!   protocol's enums are stored as their numbers, which a renamed value leaves alone; a split's
//!   axis is stored as a word, and follows the rule for fields.
//! - Anything else bumps [`VERSION`], and [`load`] goes on reading every earlier version.
//!   Version 2 is the first that can hold a pane on another machine in a tab's tree (MIP-8, Fencil:
//!   spanning-tab-replicated-tree-with-foreign-leaves),
//!   which a version-1 daemon's parser cannot read. A file is written at the oldest version
//!   that holds it ([`version_for`]), so a daemon downgraded before anybody made a tab spanning
//!   machines still reads its file; one with such a tab refuses a version-2 file and saves
//!   nothing over it. Version 3 holds canvases. A live or remembered canvas points at its
//!   document file instead of carrying a terminal's directory, grid or resume command.
//!   Version 4 also holds the targets of live and remembered conversation panes.
//!   Version 5 holds floating panes and the saved placements they can return to.
//!   Version 6 can point to a committed prefix of a pane's work history, kept beside the state file.
//!   Version 7 can zoom a tab on more than one tile. Version 8 holds the quick terminal, version 9
//!   a pane that floats over a window, and version 10 a pane kept out of the sidebar. Version 11
//!   holds a pane that holds rows, or whose type is not one Zeno ships.
//! - A fixture is frozen once written. A new version gets a fixture of its own, and so does a
//!   setting added since the last fixture: the tests' `FIXTURES` says which fixture holds which
//!   setting, and fails until every setting is held by one.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::pane_type::Content;
use zeno_daemon_proto as proto;

use crate::clock::{self, Moment};
use crate::operations::Record;
use crate::pane_types::TypeIdentity;
use crate::pty::Grid;
use crate::session::{Shared, valid_name, valid_ratio};
#[cfg(debug_assertions)]
use crate::settle;
use crate::settle::Round;
use crate::tab_layout::{FloatingLocation, Layout};
use crate::tree::{Neighbours, Node};

/// The file's format. A daemon reads every version up to its own and refuses a newer one.
pub(crate) const CANVAS_VERSION: u32 = 3;
pub(crate) const CONVERSATION_VERSION: u32 = 4;
pub(crate) const FLOATING_VERSION: u32 = 5;
const WORK_HISTORY_VERSION: u32 = 6;
const MULTI_PANE_ZOOM_VERSION: u32 = 7;
const QUICK_TERMINAL_VERSION: u32 = 8;
const WINDOW_FLOAT_VERSION: u32 = 9;
const PANE_SIDEBAR_VERSION: u32 = 10;
const PANE_TYPE_VERSION: u32 = 11;
pub(crate) const VERSION: u32 = PANE_TYPE_VERSION;

/// How long after a change the state is written. Later changes do not push it back, so a pane
/// retitling itself every second cannot put the write off forever.
const DELAY: Duration = Duration::from_secs(1);

/// How long after a write fails it is tried again, doubling at each failure in a row, and how
/// many times in a row before the next try waits for a change. A disk that was full or a
/// directory that was away often comes back, and with no change to prompt another write an idle
/// daemon would keep a file that says less than it knows: the resume of an agent that quit,
/// which a restart then runs. Bounded, at about twenty minutes in all, so a disk that stays
/// broken does not fill the log with the same warning.
const RETRY_AFTER: Duration = Duration::from_secs(5);
const RETRIES: u32 = 8;

/// What became of a state the persister was to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wrote {
    /// The file holds it.
    Durable,
    /// This daemon's next start would refuse it, or it would not encode: a bug, and no later
    /// try fares better.
    Refused,
    /// The write failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct State {
    #[serde(skip)]
    pub(crate) work_history_unreadable: bool,
    /// A reopen can become a live pane while this older state is being written.
    #[serde(skip)]
    pub(crate) reopening_work_logs: Vec<Arc<crate::post_history::Snapshot>>,
    pub(crate) version: u32,
    /// The daemon that wrote it, for a person reading the file.
    pub(crate) daemon: String,
    pub(crate) settings: proto::Settings,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) panes: Vec<Pane>,
    /// The words of the panes that closed most recently, oldest first, so a restarted daemon
    /// goes on passing over them. Absent from a file written before it was kept.
    #[serde(default)]
    pub(crate) released_callsigns: Vec<String>,
    /// The panes made for programs through the API in the last day, by operation id, so that a
    /// repeat after a restart or a handoff makes none (`crate::operations`). Absent from a file
    /// written before it was kept, or while none is remembered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pane_operations: Vec<Record<Made>>,
    /// The closed panes a reopen can bring back, oldest first ([`ClosedPane`]). Absent from a file
    /// written before they were kept, or while none is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) closed_panes: Vec<ClosedPane>,
}

impl State {
    pub(crate) fn version_for_contents(&self) -> u32 {
        if self.recorded_panes().any(Pane::needs_types) {
            PANE_TYPE_VERSION
        } else if self.recorded_panes().any(|pane| pane.show_in_sidebar == Some(false)) {
            PANE_SIDEBAR_VERSION
        } else if self.panes.iter().any(|pane| pane.window_float.is_some()) {
            WINDOW_FLOAT_VERSION
        } else if self.panes.iter().any(|pane| pane.quick_terminal) {
            QUICK_TERMINAL_VERSION
        } else if self.tabs.iter().any(|tab| !tab.zoomed_panes.is_empty()) {
            MULTI_PANE_ZOOM_VERSION
        } else if self.has_work_history() {
            WORK_HISTORY_VERSION
        } else if self.has_floats() {
            FLOATING_VERSION
        } else if self.has_conversations() {
            CONVERSATION_VERSION
        } else if self.canvas_names().next().is_some() {
            CANVAS_VERSION
        } else if self.tabs.iter().any(|tab| tab.layout.has_foreign()) {
            2
        } else {
            1
        }
    }

    /// The panes that are open, then those a reopen can bring back.
    pub(crate) fn recorded_panes(&self) -> impl Iterator<Item = &Pane> {
        self.panes.iter().chain(self.closed_panes.iter().map(|closed| &closed.pane))
    }

    fn recorded_panes_mut(&mut self) -> impl Iterator<Item = &mut Pane> {
        self.panes.iter_mut().chain(self.closed_panes.iter_mut().map(|closed| &mut closed.pane))
    }

    fn has_work_history(&self) -> bool {
        self.post_log_ids().next().is_some()
    }

    fn post_log_ids(&self) -> impl Iterator<Item = &str> {
        self.recorded_panes().filter_map(|pane| pane.episodes.post_log_id())
    }

    fn read_work_history(&mut self, path: &Path) {
        let mut unreadable = false;
        for pane in self.recorded_panes_mut() {
            if let Err(error) = pane.episodes.read_posts(path) {
                log::warn(
                    "daemon.state.work_history_unreadable",
                    fields! {
                        "path" => path.display(),
                        "pane" => pane.name,
                        "history" => pane.episodes.post_log_id().unwrap_or_default(),
                        "error" => error,
                        "impact" => "the pane restores, but a previously counted post may begin work again",
                    },
                );
                pane.episodes.forget_unreadable_post_log();
                unreadable = true;
            }
        }
        self.work_history_unreadable = unreadable;
    }

    pub(crate) fn adopt_work_history(&mut self, path: &Path) {
        for pane in self.recorded_panes_mut() {
            if let Err(error) = pane.episodes.adopt_post_log(path) {
                log::warn(
                    "daemon.state.work_history_adoption_failed",
                    fields! {
                        "path" => path.display(),
                        "pane" => pane.name,
                        "error" => error,
                        "impact" => "the next save records the history received in the handoff in a new log",
                    },
                );
            }
        }
    }

    fn write_work_history(
        &mut self,
        path: &Path,
    ) -> std::io::Result<Vec<crate::post_history::Written>> {
        let mut writes = Vec::new();
        for pane in self.recorded_panes_mut() {
            if let Some(written) = pane.episodes.write_posts(path)? {
                writes.push(written);
            }
        }
        self.version = self.version_for_contents();
        Ok(writes)
    }

    pub(crate) fn has_floats(&self) -> bool {
        self.tabs.iter().any(|tab| !tab.layout.floating.is_empty())
            || self.panes.iter().any(|pane| has_float_location(pane.hidden_from.as_ref()))
            || self.closed_panes.iter().any(|closed| {
                closed.tab.floating.is_some()
                    || has_float_location(closed.pane.hidden_from.as_ref())
            })
    }

    pub(crate) fn has_conversations(&self) -> bool {
        self.panes
            .iter()
            .chain(self.closed_panes.iter().map(|closed| &closed.pane))
            .any(|pane| pane.conversation.is_some())
    }

    pub(crate) fn canvas_names(&self) -> impl Iterator<Item = &str> {
        self.panes
            .iter()
            .chain(self.closed_panes.iter().map(|closed| &closed.pane))
            .filter(|pane| pane.canvas.is_some())
            .map(|pane| pane.name.as_str())
    }

    /// When the first closed pane goes that leaves something behind until the next write: a canvas
    /// its document, and a pane of a type the format an older daemon cannot read.
    fn closed_expiry(&self) -> Option<Moment> {
        let now = clock::now_ms();
        self.closed_panes
            .iter()
            .filter(|closed| closed.pane.canvas.is_some() || closed.pane.needs_types())
            .map(|closed| closed.until_ms.saturating_sub(now))
            .min()
            .and_then(|remaining| clock::now().checked_add(Duration::from_millis(remaining)))
    }
}

fn has_float_location(tab: Option<&ClosedTab>) -> bool {
    tab.is_some_and(|tab| tab.floating.is_some())
}

/// A closed pane, remembered so that a reopen brings it back (`proto::ClosedPane`): the pane as
/// a restart would bring it back, and where it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ClosedPane {
    pub(crate) pane: Pane,
    /// The agent it ran, as its record named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
    /// Milliseconds since 1970, on this machine's clock.
    pub(crate) closed_at_ms: u64,
    pub(crate) until_ms: u64,
    pub(crate) tab: ClosedTab,
    /// The process groups its close hung up, which a reopen waits to be gone. Written down so that
    /// a handoff's successor waits on them too. A restart reading the file drops them, since its
    /// predecessor's processes are gone and their numbers may have been given to others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) groups: Vec<i32>,
    /// A reopen is starting it. It stays remembered until the pane opens, so that a handoff or a
    /// restart meanwhile keeps it, and is not offered to a second reopen.
    #[serde(skip)]
    pub(crate) reopening: bool,
    /// The daemon closed it because its parent had closed and it was idle
    /// (`proto::ClosedPane::closed_with_parent`), so it comes back with its parent. Kept as
    /// `with_maker`, its name when the format was set.
    #[serde(default, rename = "with_maker", skip_serializing_if = "std::ops::Not::not")]
    pub(crate) with_parent: bool,
}

impl ClosedPane {
    /// The pane as a client is told of it.
    pub(crate) fn record(&self) -> proto::ClosedPane {
        let (former_float, former_float_index) = self
            .tab
            .floating
            .as_ref()
            .map(|floating| {
                let (record, index) = floating.record(&self.pane.name);
                (Some(record), index)
            })
            .unwrap_or_default();
        proto::ClosedPane {
            closing: Some(self.pane.episodes.last_closing()).filter(|number| *number != 0),
            pane: self.pane.name.clone(),
            callsign: self.pane.callsign.clone().unwrap_or_default(),
            name: self.pane.label.clone(),
            directory: self.pane.cwd.display().to_string(),
            harness: self.agent.clone(),
            resumes: self.pane.resume.is_some(),
            parent: self.pane.parent.clone(),
            closed_at_ms: self.closed_at_ms,
            until_ms: self.until_ms,
            tab: self.tab.name.clone(),
            closed_with_parent: self.with_parent,
            conversation: self.pane.conversation.clone(),
            former_tile: self.tab.neighbours.as_ref().map(crate::tab_layout::tile_record),
            former_float,
            former_float_index,
        }
    }

    /// The pane as an API client and a plugin are told of it; `source` is this daemon.
    pub(crate) fn api_record(&self, source: zeno_api::Source) -> zeno_api::ReopenablePane {
        zeno_api::ReopenablePane {
            pane: self.pane.name.clone(),
            harness: self.agent.clone(),
            directory: self.pane.cwd.display().to_string(),
            callsign: self.pane.callsign.clone(),
            name: self.pane.label.clone(),
            closed_at_ms: Some(self.closed_at_ms),
            reopen_until_ms: Some(self.until_ms),
            parent: self.pane.parent.clone(),
            closed_with_parent: self.with_parent,
            source: Some(source),
        }
    }
}

/// The tab a closed pane was in, as it closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ClosedTab {
    #[serde(rename = "tab")]
    pub(crate) name: String,
    pub(crate) label: proto::Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<proto::TabColor>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) helpers_of: Option<String>,
    /// Where in it the pane was; absent when it was the tab's only pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) neighbours: Option<Neighbours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) floating: Option<FloatingLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) float_edit: Option<u64>,
}

/// A pane the API made, as a repeat of its operation is answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Made {
    pub(crate) pane: String,
    pub(crate) callsign: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Tab {
    #[serde(rename = "tab")]
    pub(crate) name: String,
    pub(crate) label: proto::Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<proto::TabColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) zoomed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoomed_panes: Vec<String>,
    #[serde(flatten)]
    pub(crate) layout: Layout,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) hidden: bool,
    /// The parent it was made for, when it was made for a parent's helpers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) helpers_of: Option<String>,
    /// How many times a window has written this tab's tree (`proto::Tab::layout_generation`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) layout_generation: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) local_float_revision: u64,
}

impl Tab {
    pub(crate) fn zoomed(&self) -> &[String] {
        if self.zoomed_panes.is_empty() { self.zoomed.as_slice() } else { &self.zoomed_panes }
    }

    pub(crate) fn normalize_zoom(&mut self) {
        let mut zoomed = std::mem::take(&mut self.zoomed_panes);
        zoomed.extend(self.zoomed.take());
        self.set_zoom(zoomed);
    }

    pub(crate) fn set_zoom(&mut self, zoomed: Vec<String>) {
        let mut zoomed =
            zeno_core::zoom::normalize_zoom(zoomed, self.layout.root.iter().flat_map(Node::leaves));
        self.zoomed = if zoomed.len() == 1 { zoomed.pop() } else { None };
        self.zoomed_panes = zoomed;
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a field by reference")]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts, one each")]
pub(crate) struct Pane {
    #[serde(rename = "pane")]
    pub(crate) name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) quick_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) show_in_sidebar: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<String>,
    /// Its label came from its agent's session (`proto::Pane::name_from_session`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) label_from_session: bool,
    /// Its callsign (`proto::Pane::callsign`), so it comes back called the same. Absent from a
    /// file written before callsigns, and one is drawn as the pane comes back. Kept as `word`,
    /// its name when the format was set.
    #[serde(default, rename = "word", skip_serializing_if = "Option::is_none")]
    pub(crate) callsign: Option<String>,
    #[serde(default, skip_serializing_if = "empty_path")]
    pub(crate) cwd: PathBuf,
    /// The size it was last shown at, so its shell starts at that size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grid: Option<Grid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) canvas: Option<Canvas>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) conversation: Option<proto::ConversationTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rows: Option<Rows>,
    /// Its type, when that is not the one Zeno ships for what the pane holds.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub(crate) typed: Option<PaneType>,
    /// What starts its agent's session again, when its agent reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resume: Option<Resume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) program_resume: Option<crate::program_resume::Record>,
    /// What resumes the session of the agent that crashed in the pane, for somebody who restarts
    /// it. Unlike `resume`, a daemon restoring the pane does not run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) crash_resume: Option<Resume>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) quiet: bool,
    /// The pane whose helper it is (`proto::Pane::parent`). Kept as `maker`, its name when the
    /// format was set, as are the two fields below with `maker` in theirs.
    #[serde(default, rename = "maker", skip_serializing_if = "Option::is_none")]
    pub(crate) parent: Option<String>,
    /// Its parent has closed (`proto::Pane::parent_closed`).
    #[serde(default, rename = "maker_closed", skip_serializing_if = "std::ops::Not::not")]
    pub(crate) parent_closed: bool,
    /// Whether it was quiet before its parent closed, which made it ask for the person; put back
    /// when its parent is reopened. Absent while its parent has not closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quiet_before_orphaned: Option<bool>,
    /// The settings plugins have for this pane alone (`proto::Pane::plugin_settings`), each
    /// plugin's keys by its name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) plugin_settings: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    /// The person took it over after its parent closed, by reopening it alone or bringing it on
    /// screen, so it does not close once idle as its parent's other helpers do. Cleared when its
    /// parent is reopened.
    #[serde(
        default,
        rename = "kept_after_maker_closed",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(crate) kept_after_parent_closed: bool,
    /// Where it was when somebody hid it, so that showing it puts it back there; absent while it
    /// is not hidden, or was hidden as it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hidden_from: Option<ClosedTab>,
    /// The window it floats over (`proto::Pane::window_float`). It is then alone in a hidden tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) window_float: Option<WindowFloat>,
    /// `proto::Pane::window_float_rev`, kept while the pane floats over no window so that a
    /// request made against an older decision is still refused after a restart.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) window_float_rev: u64,
    /// Its context generation (`proto::Pane::context_generation`), which the pane continues from, raised
    /// once, when it comes back.
    #[serde(default, rename = "context", skip_serializing_if = "is_zero")]
    pub(crate) context_generation: u64,
    #[serde(default, skip_serializing_if = "crate::episodes::Saved::is_empty")]
    pub(crate) episodes: crate::episodes::Saved,
}

impl Pane {
    /// What the pane holds. None in a file this daemon did not write.
    pub(crate) fn content(&self) -> Option<Content> {
        if self.canvas.is_some() {
            Some(Content::Web)
        } else if self.conversation.is_some() {
            Some(Content::Conversation)
        } else if self.rows.is_some() {
            Some(Content::Rows)
        } else {
            self.grid.map(|_| Content::Shell)
        }
    }

    /// Whether only a daemon that knows pane types can hold it.
    pub(crate) fn needs_types(&self) -> bool {
        self.rows.is_some() || self.typed.is_some()
    }

    /// What its type called it.
    pub(crate) fn type_title(&self) -> String {
        self.typed.as_ref().map(|typed| typed.title.clone()).unwrap_or_default()
    }

    /// The type its record names.
    pub(crate) fn type_record(&self) -> Option<proto::PaneType> {
        match &self.typed {
            Some(saved) => Some(saved.identity.record()),
            None => self.content().and_then(proto::PaneType::builtin),
        }
    }
}

/// A pane that holds rows. The rows are not kept: its type gives them again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Rows {
    /// The size they were last drawn at.
    pub(crate) grid: Grid,
}

/// A pane's type, and what the type's code starts from again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PaneType {
    #[serde(flatten)]
    pub(crate) identity: TypeIdentity,
    /// What the pane was made with.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub(crate) args: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub(crate) fields: serde_json::Map<String, serde_json::Value>,
    /// The piece that has the keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) focus: Option<String>,
    /// What the code last called the pane, which it is called until the code runs again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) title: String,
}

impl PaneType {
    /// The type of a pane being made with `args`, before its code has run.
    pub(crate) fn new(
        identity: TypeIdentity,
        args: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        let (fields, focus, title) = (serde_json::Map::new(), None, String::new());
        PaneType { identity, args, fields, focus, title }
    }
}

/// The window a pane floats over. Its rev is the pane's `window_float_rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WindowFloat {
    pub(crate) workstation_daemon: String,
    pub(crate) window_id: String,
}

/// A pane record's own plugin settings as the state file keeps them: each plugin's keys as a
/// table rather than as the JSON text the protocol carries. One that does not read as a table is
/// left out, which no setting the daemon checked can be.
pub(crate) fn plugin_settings(
    record: &std::collections::HashMap<String, String>,
) -> BTreeMap<String, serde_json::Map<String, serde_json::Value>> {
    record
        .iter()
        .filter_map(|(plugin, json)| Some((plugin.clone(), serde_json::from_str(json).ok()?)))
        .collect()
}

/// The saved form of a pane's own plugin settings as its record carries them.
pub(crate) fn plugin_settings_record(
    saved: &BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
) -> std::collections::HashMap<String, String> {
    saved
        .iter()
        .map(|(plugin, table)| {
            (plugin.clone(), serde_json::Value::Object(table.clone()).to_string())
        })
        .collect()
}

fn empty_path(path: &Path) -> bool {
    path.as_os_str().is_empty()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Canvas {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) opened_by: Option<String>,
    /// Whether nothing was written to it when this was saved, so that it may have no file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) is_empty: bool,
}

/// The command that starts a pane's agent session again after a restart: the agent's manifest's
/// `[session] resume`, filled in with the session's id and the arguments the agent was running
/// with, as they were when the session was reported (`zeno_detect::Resume`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Resume {
    pub(crate) agent: String,
    pub(crate) session: String,
    pub(crate) command: Vec<String>,
    /// Why the arguments did not go along, when they did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) uncarried: Option<String>,
    /// The variables the agent was last restarted with (`pane.restart --env`), set again for
    /// it. Their values can be secrets, such as a proxy's password, so they are kept here, in a
    /// file only the user can read, and never in a record, an event or the run log.
    #[serde(default, skip_serializing_if = "Environment::is_empty")]
    pub(crate) env: Environment,
    /// The flags in `command` whose value may name a file (`[session] resume_files`), dropped
    /// when the resume runs if the file has gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) files: Vec<String>,
    /// What a pane's record says it runs, where that is not `command` ([`Resume::starts_a_helper`]).
    #[serde(skip)]
    pub(crate) runs_as: Option<proto::SessionResume>,
}

/// Variables and their values, which say only their names when debug-printed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Environment(pub(crate) BTreeMap<String, String>);

impl Environment {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn pairs(&self) -> Vec<(&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect()
    }
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_list().entries(self.0.keys()).finish()
    }
}

impl Resume {
    /// This resume without the argument that would start one of the harness's helpers in place of
    /// the agent (a manifest's `own_arguments`), as one recorded from the helper's own command line
    /// holds; None when it holds none. The agent's flags were never in it, which `uncarried` says.
    pub(crate) fn without_own_argument(&self, manifests: &zeno_detect::Manifests) -> Option<Self> {
        let agent = zeno_detect::Agent::new(&self.agent);
        let (command, helper) =
            manifests.resume_without_own_argument(&agent, &self.session, &self.command)?;
        let uncarried = format!(
            "it was recorded from a helper process started with {helper}, so any flags the agent \
             itself had are not known"
        );
        Some(Resume { command, uncarried: Some(uncarried), runs_as: None, ..self.clone() })
    }

    /// Whether it holds such an argument. A pane keeps the resume that way until the agent runs
    /// from it, which is what says that the pane last ran a helper in the agent's place.
    pub(crate) fn starts_a_helper(&self, manifests: Option<&zeno_detect::Manifests>) -> bool {
        manifests.is_some_and(|manifests| self.without_own_argument(manifests).is_some())
    }

    /// Whether `other` is of the same session. Another harness can give one of its own the same id.
    pub(crate) fn same_session(
        &self,
        other: &Resume,
        manifests: Option<&zeno_detect::Manifests>,
    ) -> bool {
        self.session == other.session
            && crate::session::shares_sessions(manifests, &self.agent, &other.agent)
    }

    /// This resume as it starts the agent.
    pub(crate) fn for_agent(&self, manifests: Option<&zeno_detect::Manifests>) -> Resume {
        manifests
            .and_then(|manifests| self.without_own_argument(manifests))
            .unwrap_or_else(|| self.clone())
    }

    /// The resume as it can run now in `cwd`: less each flag naming a file that has gone, since
    /// the agent would stop at once without it, and saying so in `uncarried`.
    pub(crate) fn runnable(&self, pane: &str, cwd: &Path) -> Resume {
        let exists = |path: &str| cwd.join(path).exists();
        let (command, dropped) =
            zeno_detect::without_gone_files(&self.command, &self.files, exists);
        if dropped.is_empty() {
            return self.clone();
        }
        let flags = dropped.join(" ");
        log::warn(
            "session.resume.file_gone",
            fields! {
                "pane" => pane,
                "agent" => self.agent,
                "flags" => flags,
                "impact" => "the agent's session is resumed without those flags, so whatever the \
                             files set up, such as settings or MCP servers, is not set up again",
                "check" => "whether a wrapper deleted the files after the agent read them; a \
                            wrapper that names its own resume in ZENO_RESUME sets them up again",
            },
        );
        let said = format!("{flags} named a file that had gone, so it was left out");
        let uncarried = match &self.uncarried {
            Some(why) => format!("{why}; {said}"),
            None => said,
        };
        Resume { command, uncarried: Some(uncarried), ..self.clone() }
    }

    /// The line the pane's shell runs to resume the session, with its variables set.
    pub(crate) fn line(&self, shell: &str) -> String {
        let command = crate::spawn::command_line(shell, &self.command);
        crate::spawn::with_variables(shell, &self.env.pairs(), &command)
    }

    /// The resume as a pane's record carries it.
    pub(crate) fn record(&self) -> proto::SessionResume {
        self.runs_as.clone().unwrap_or_else(|| proto::SessionResume {
            command: self.command.clone(),
            uncarried: self.uncarried.clone(),
        })
    }
}

/// The file beside a daemon's socket: `~/.zeno/daemon/<install>.state.json`.
pub(crate) fn path_for(socket: &Path) -> PathBuf {
    socket.with_extension("state.json")
}

/// What a daemon found where its state is kept.
#[derive(Debug, PartialEq)]
pub(crate) enum Loaded {
    Nothing,
    // Boxed: a state is several hundred bytes, and every other answer a few.
    State(Box<State>),
    /// Written by a newer daemon, in a format this one cannot read.
    Newer(u32),
    /// Not a state this daemon could have written.
    Corrupt(String),
    /// There, and not readable.
    Unreadable(String),
}

pub(crate) fn load(path: &Path) -> Loaded {
    let mut loaded = load_recorded_state(path);
    if let Loaded::State(state) = &mut loaded {
        state.read_work_history(path);
    }
    loaded
}

pub(crate) fn load_recorded_state(path: &Path) -> Loaded {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Loaded::Nothing,
                _ => Loaded::Unreadable(error.to_string()),
            }
        }
        Err(error) => Loaded::Unreadable(error.to_string()),
    }
}

/// A state as the file holds it, from wherever it came: a daemon handing its panes over sends
/// the state in the same format, under the same rules.
pub(crate) fn parse(bytes: &[u8]) -> Loaded {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    // The version first, on its own: a newer daemon's file may not parse as this one's at all,
    // and must still be told apart from a damaged one.
    let version = match serde_json::from_slice::<Versioned>(bytes) {
        Ok(versioned) => versioned.version,
        Err(error) => return Loaded::Corrupt(error.to_string()),
    };
    if version > VERSION {
        return Loaded::Newer(version);
    }
    match serde_json::from_slice::<State>(bytes) {
        Ok(mut state) => match validate(&state) {
            Ok(()) => {
                for pane in state.recorded_panes_mut() {
                    pane.episodes.index_embedded_posts();
                }
                Loaded::State(Box::new(state))
            }
            Err(why) => Loaded::Corrupt(why),
        },
        Err(error) => Loaded::Corrupt(error.to_string()),
    }
}

/// Holds a state to what this daemon could have written, so that restoring it cannot build a
/// tab this daemon's requests could not.
fn validate(state: &State) -> Result<(), String> {
    validate_quick_terminal(state)?;
    validate_window_floats(state)?;
    if state.version < WORK_HISTORY_VERSION && state.has_work_history() {
        return Err(format!("work history requires state format {WORK_HISTORY_VERSION}"));
    }
    if state.version < FLOATING_VERSION && state.has_floats() {
        return Err(format!("floating panes require state format {FLOATING_VERSION}"));
    }
    let mut tabs = HashSet::new();
    let mut placed = HashSet::new();
    for tab in &state.tabs {
        valid_name("tab", &tab.name)?;
        if !tabs.insert(&tab.name) {
            return Err(format!("tab {} is recorded twice", tab.name));
        }
        let panes = tab.layout.local_members();
        if panes.is_empty() {
            return Err(format!("tab {} holds none of this daemon's panes", tab.name));
        }
        for pane in &panes {
            valid_name("pane", pane)?;
            if !placed.insert(pane.to_string()) {
                return Err(format!("pane {pane} is in two places"));
            }
        }
        let mut leaves = HashSet::new();
        for leaf in tab.layout.members() {
            valid_name("pane", leaf)?;
            if !leaves.insert(leaf) {
                return Err(format!("tab {} names {leaf} twice", tab.name));
            }
        }
        if tab.layout.has_foreign() && state.version < 2 {
            return Err(format!(
                "tab {} holds another machine's pane, which a version-{} file cannot",
                tab.name, state.version
            ));
        }
        if let Some(root) = &tab.layout.root {
            ratios(root)?;
        }
        tab.layout.validate_floating()?;
        if let Some(zoomed) = &tab.zoomed
            && !tab.layout.has_tile(zoomed)
        {
            return Err(format!("tab {} zooms {zoomed}, which it does not hold", tab.name));
        }
        if !tab.zoomed_panes.is_empty() {
            if state.version < MULTI_PANE_ZOOM_VERSION {
                return Err(format!(
                    "multi-pane zoom requires state format {MULTI_PANE_ZOOM_VERSION}"
                ));
            }
            let tiles = tab.layout.root.iter().flat_map(Node::leaves);
            if tab.zoomed.is_some()
                || tab.zoomed_panes.len() < 2
                || zeno_core::zoom::normalize_zoom(tab.zoomed_panes.clone(), tiles)
                    != tab.zoomed_panes
            {
                return Err(format!("tab {} has an invalid multi-pane zoom", tab.name));
            }
        }
    }
    let mut recorded = HashSet::new();
    for pane in &state.panes {
        if !recorded.insert(pane.name.as_str()) {
            return Err(format!("pane {} is recorded twice", pane.name));
        }
        if !placed.contains(&pane.name) {
            return Err(format!("pane {} is in no tab", pane.name));
        }
        validate_pane(pane, state.version)?;
    }
    for closed in &state.closed_panes {
        validate_pane(&closed.pane, state.version)?;
        validate_return(&closed.pane.name, Some(&closed.tab))?;
    }
    if let Some(missing) = placed.iter().find(|pane| !recorded.contains(pane.as_str())) {
        return Err(format!("pane {missing} is in a tab and not recorded"));
    }
    if state.settings.palette.as_ref().is_some_and(|palette| palette.entries.len() > 256) {
        return Err("the palette has more than 256 entries".to_string());
    }
    Ok(())
}

fn validate_quick_terminal(state: &State) -> Result<(), String> {
    if state.closed_panes.iter().any(|closed| closed.pane.quick_terminal) {
        return Err("a closed quick terminal cannot be reopened".to_string());
    }
    let mut marked = state.panes.iter().filter(|pane| pane.quick_terminal);
    let Some(pane) = marked.next() else { return Ok(()) };
    if state.version < QUICK_TERMINAL_VERSION {
        return Err(format!("a quick terminal requires state format {QUICK_TERMINAL_VERSION}"));
    }
    if marked.next().is_some() {
        return Err("more than one pane is marked as the quick terminal".to_string());
    }
    if pane.canvas.is_some()
        || pane.conversation.is_some()
        || pane.rows.is_some()
        || pane.parent.is_some()
        || !state.tabs.iter().any(|tab| {
            tab.hidden
                && tab.helpers_of.is_none()
                && tab.layout.floating.is_empty()
                && matches!(&tab.layout.root, Some(Node::Pane(id)) if id == &pane.name)
        })
    {
        return Err("the quick terminal must be alone in a hidden terminal tab".to_string());
    }
    Ok(())
}

fn validate_window_floats(state: &State) -> Result<(), String> {
    if state.closed_panes.iter().any(|closed| closed.pane.window_float.is_some()) {
        return Err("a closed pane floats over no window".to_string());
    }
    for pane in state.panes.iter().filter(|pane| pane.window_float.is_some()) {
        if state.version < WINDOW_FLOAT_VERSION {
            return Err(format!(
                "a pane floating over a window requires state format {WINDOW_FLOAT_VERSION}"
            ));
        }
        let alone = state.tabs.iter().any(|tab| {
            tab.hidden
                && tab.helpers_of.is_none()
                && tab.layout.floating.is_empty()
                && matches!(&tab.layout.root, Some(Node::Pane(id)) if id == &pane.name)
        });
        if pane.quick_terminal || !alone || pane.window_float_rev == 0 {
            return Err(format!(
                "{} floats over a window, so it must be alone in a hidden tab, with a rev, and \
                 not the quick terminal",
                pane.name
            ));
        }
    }
    Ok(())
}

fn validate_pane(pane: &Pane, version: u32) -> Result<(), String> {
    validate_return(&pane.name, pane.hidden_from.as_ref())?;
    if pane.show_in_sidebar == Some(false) && version < PANE_SIDEBAR_VERSION {
        return Err(format!(
            "excluding pane {} from the sidebar requires state format {PANE_SIDEBAR_VERSION}",
            pane.name
        ));
    }
    if pane.needs_types() && version < PANE_TYPE_VERSION {
        return Err(format!(
            "the type of pane {} requires state format {PANE_TYPE_VERSION}",
            pane.name
        ));
    }
    if pane.typed.as_ref().is_some_and(|saved| saved.identity.name.is_empty()) {
        return Err(format!("pane {} has a type with no name", pane.name));
    }
    match pane.content() {
        Some(Content::Conversation) => {
            let conversation = pane.conversation.as_ref().expect("it holds a conversation");
            if version < CONVERSATION_VERSION {
                return Err(format!(
                    "conversation {} requires state format {CONVERSATION_VERSION}",
                    pane.name
                ));
            }
            valid_name("pane", &pane.name)?;
            validate_conversation(conversation)?;
            holds_no_shell(pane)
        }
        Some(Content::Web) => {
            let canvas = pane.canvas.as_ref().expect("it holds a canvas");
            if version < CANVAS_VERSION {
                return Err(format!("canvas {} requires state format {CANVAS_VERSION}", pane.name));
            }
            valid_name("pane", &pane.name)?;
            if let Some(opened_by) = &canvas.opened_by {
                valid_name("opening pane", opened_by)?;
            }
            holds_no_shell(pane)
        }
        Some(Content::Rows) => {
            let grid = pane.rows.as_ref().expect("it holds rows").grid;
            valid_name("pane", &pane.name)?;
            if pane.typed.is_none() {
                return Err(format!("pane {} holds rows and has no type to draw them", pane.name));
            }
            if grid.cols == 0 || grid.rows == 0 {
                return Err(format!("pane {} has no cells", pane.name));
            }
            holds_no_shell(pane)
        }
        Some(Content::Shell) | None => {
            if pane.grid.is_none_or(|grid| grid.cols == 0 || grid.rows == 0) {
                Err(format!("pane {} has no cells", pane.name))
            } else if pane.program_resume.as_ref().is_some_and(|resume| !resume.valid()) {
                Err(format!("pane {} has an invalid program resume record", pane.name))
            } else {
                Ok(())
            }
        }
    }
}

/// Holds a pane that is not a shell to one content, and to nothing only a shell has.
fn holds_no_shell(pane: &Pane) -> Result<(), String> {
    let held = [pane.canvas.is_some(), pane.conversation.is_some(), pane.rows.is_some()];
    if held.into_iter().filter(|held| *held).count() > 1
        || pane.grid.is_some()
        || !pane.cwd.as_os_str().is_empty()
        || pane.resume.is_some()
        || pane.program_resume.is_some()
        || pane.parent.is_some()
    {
        return Err(format!("pane {} carries the state of more than one content", pane.name));
    }
    Ok(())
}

fn validate_return(pane: &str, tab: Option<&ClosedTab>) -> Result<(), String> {
    if tab.is_some_and(|tab| tab.float_edit == Some(0)) {
        return Err(format!("pane {pane} has a zero floating revision"));
    }
    if let Some(tab) = tab
        && let Some(floating) = &tab.floating
    {
        if tab.neighbours.is_some() {
            return Err(format!("pane {pane} has two places to return to"));
        }
        floating.placement.validate(pane)?;
    }
    Ok(())
}

pub(crate) fn validate_conversation(
    conversation: &proto::ConversationTarget,
) -> Result<(), String> {
    if conversation.daemon.len() > 255 || !crate::api::identity::is_identity(&conversation.daemon) {
        return Err("a conversation needs a messaging daemon ID".into());
    }
    zeno_msg::check_group(&conversation.group)
        .map_err(|_| "a conversation needs a group name as kept at its home daemon".into())
}

fn ratios(node: &Node) -> Result<(), String> {
    if let Node::Split { ratio, first, second, .. } = node {
        valid_ratio(*ratio)?;
        ratios(first)?;
        ratios(second)?;
    }
    Ok(())
}

/// Moves a file this daemon cannot use out of the way, keeping it as `<file>.<why>-<seconds>`, and
/// says where it went.
pub(crate) fn move_aside(path: &Path, why: &str) -> std::io::Result<PathBuf> {
    let aside = aside(path, why);
    std::fs::rename(path, &aside)?;
    Ok(aside)
}

pub(crate) fn recovery_files(path: &Path) -> std::io::Result<Vec<(PathBuf, bool)>> {
    let Some(basename) = path.file_name() else { return Ok(Vec::new()) };
    let parent =
        path.parent().filter(|part| !part.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(suffix) = name.as_bytes().strip_prefix(basename.as_bytes()) else { continue };
        for (prefix, corrupt) in [(b".corrupt-".as_slice(), true), (b".unrestored-", false)] {
            if suffix
                .strip_prefix(prefix)
                .is_some_and(|time| !time.is_empty() && time.iter().all(u8::is_ascii_digit))
            {
                backups.push((entry.path(), corrupt));
            }
        }
    }
    Ok(backups)
}

/// Copies the file at `path` beside itself, as `<file>.unrestored-<seconds>`: what a previous
/// run saved, kept for a person when this run could not bring all of it back and its next write
/// will leave the rest out.
pub(crate) fn keep_aside(path: &Path) -> std::io::Result<PathBuf> {
    let mut seconds = seconds_since_epoch();
    loop {
        let aside = aside_at(path, "unrestored", seconds);
        match std::fs::symlink_metadata(&aside) {
            Ok(_) => seconds += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                copy_as(path, &aside)?;
                return Ok(aside);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Copies `path` to `copy` under another name first and renames it, so no copy is ever found
/// half written, and none is left behind when either step fails.
fn copy_as(path: &Path, copy: &Path) -> std::io::Result<()> {
    let mut copying = path.as_os_str().to_owned();
    copying.push(".copying");
    let copied = std::fs::copy(path, &copying)
        .and_then(|_| File::open(&copying)?.sync_all())
        .and_then(|()| std::fs::rename(&copying, copy))
        .and_then(|()| File::open(copy.parent().unwrap_or(Path::new(".")))?.sync_all());
    if copied.is_err() {
        let _ = std::fs::remove_file(&copying);
    }
    copied
}

fn aside(path: &Path, why: &str) -> PathBuf {
    aside_at(path, why, seconds_since_epoch())
}

fn seconds_since_epoch() -> u64 {
    clock::machine_wall().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn aside_at(path: &Path, why: &str, seconds: u64) -> PathBuf {
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".{why}-{seconds}"));
    PathBuf::from(aside)
}

fn temporary(path: &Path) -> PathBuf {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    PathBuf::from(temporary)
}

/// Writes `bytes` as the file at `path`, so that at every moment the path holds either what it
/// held before or all of `bytes`.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_temporary(path, bytes)?;
    commit(path)
}

/// Writes `bytes` as the file at `path`, whole or not at all, as [`write`] does, without syncing
/// the directory after the rename. The file's own data reaches the disk before the rename -
/// `sync_data` is F_FULLFSYNC on macOS and fdatasync on Linux - so the path never names a file
/// whose contents were lost; what a power loss can undo is the rename, leaving the earlier whole
/// file in place.
///
/// For state that is written often and costs little to lose its latest change to. What a
/// session's tabs are keeps [`write`], since that is somebody's work. The message service's state
/// is written on every post and read, where syncing the directory too took a save from 5 ms to
/// 10 ms on an Apple silicon Mac; its latest change lost costs a message shown as unread again, a
/// wake repeated, or a session joined that moment joining again. A group's policy and pause are
/// read back from its log, which is appended and synced first.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(temporary(path))?;
    file.write_all(bytes)?;
    file.sync_data()?;
    std::fs::rename(temporary(path), path)
}

fn write_temporary(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(temporary(path))?;
    file.write_all(bytes)?;
    // To the disk itself, before the rename can make it the file: F_FULLFSYNC on macOS.
    file.sync_all()
}

fn commit(path: &Path) -> std::io::Result<()> {
    std::fs::rename(temporary(path), path)?;
    // The rename is an entry in the directory, which has to reach the disk too.
    File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// Writes the session's state a second after it changes, and once more as the daemon stops.
#[derive(Debug)]
pub(crate) struct Persister {
    path: PathBuf,
    pending: Mutex<Pending>,
    reopening_logs: Mutex<Vec<Weak<crate::post_history::Snapshot>>>,
    woken: Condvar,
    round: Round,
    /// Every state written, for tests to see what the file held along the way.
    #[cfg(test)]
    writes: Mutex<Vec<State>>,
}

/// What the persist thread took out of the session.
pub(crate) enum Copied {
    /// The state, and when it next changes with nothing else to say so.
    State(Box<State>, Option<Moment>),
    /// The daemon has begun to stop, and has handed over what to leave behind.
    Stopping,
    /// The session is gone.
    Gone,
}

#[derive(Debug)]
struct Pending {
    phase: Phase,
    /// When the first change not yet written happened.
    changed: Option<Instant>,
    /// The state as the daemon began to stop, to write before it exits.
    last: Option<State>,
    /// A copy or a write is under way.
    writing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Saved tabs are coming back. Nothing is written: until they are all back the session
    /// holds less than the file, and a write would lose the difference.
    Restoring,
    Writing,
    /// The daemon is handing its panes to another, which writes the file once it serves.
    Paused,
    /// The daemon is stopping, and its last state is being written.
    Stopping,
    Stopped,
    /// Never writes: the file there is not this daemon's to replace.
    Off,
}

impl Persister {
    /// A persister for the file at `path`, writing nothing until [`Persister::arm`], and nothing
    /// ever if `disabled`.
    pub(crate) fn new(path: PathBuf, disabled: bool) -> Arc<Persister> {
        let phase = if disabled { Phase::Off } else { Phase::Restoring };
        Arc::new(Persister {
            path,
            pending: Mutex::new(Pending { phase, changed: None, last: None, writing: false }),
            reopening_logs: Mutex::default(),
            woken: Condvar::new(),
            round: Round::default(),
            #[cfg(test)]
            writes: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn pin_reopening_log(
        &self,
        episodes: &crate::episodes::Saved,
    ) -> Option<Arc<crate::post_history::Snapshot>> {
        let snapshot = Arc::new(episodes.post_snapshot()?);
        poison::lock(&self.reopening_logs, "daemon.persist.reopening_logs")
            .push(Arc::downgrade(&snapshot));
        Some(snapshot)
    }

    pub(crate) fn reopening_work_logs(&self) -> Vec<Arc<crate::post_history::Snapshot>> {
        let mut logs = Vec::new();
        poison::lock(&self.reopening_logs, "daemon.persist.reopening_logs").retain(|pin| {
            let Some(snapshot) = pin.upgrade() else { return false };
            logs.push(snapshot);
            true
        });
        logs
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        poison::lock(&self.pending, "daemon.persist")
    }

    /// Starts the thread that writes. Called with the session's `Shared`, which it locks only
    /// to copy the state out.
    pub(crate) fn start(self: &Arc<Persister>, shared: Weak<Shared>) {
        if self.pending().phase == Phase::Off {
            return;
        }
        let persister = Arc::clone(self);
        let entry = self.round.start();
        let started = std::thread::Builder::new().name("persist".to_string()).spawn(move || {
            entry.here();
            persister.run(
                || match shared.upgrade() {
                    None => Copied::Gone,
                    Some(shared) => {
                        let mut session = shared.lock();
                        let due = session.drop_resumes_left(clock::now());
                        session
                            .saved_unless_stopping()
                            .map_or(Copied::Stopping, |state| Copied::State(Box::new(state), due))
                    }
                },
                |state, durable| {
                    if let Some(shared) = shared.upgrade() {
                        shared.collect_canvas_files(state, durable);
                        shared.collect_scrollback_files(durable);
                    }
                },
            );
        });
        if let Err(error) = started {
            // Nothing will ever write, so a stop must not wait for a write.
            self.pending().phase = Phase::Off;
            log::error(
                "daemon.state.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "nothing this daemon holds is written down, so a restart brings \
                                 back what the file held when it started",
                    "check" => "whether the daemon is out of threads",
                },
            );
        }
    }

    /// Something a restart would need changed.
    pub(crate) fn changed(&self) {
        let mut pending = self.pending();
        if pending.changed.is_none() {
            pending.changed = Some(clock::machine_now());
            self.woken.notify_all();
        }
    }

    /// Has what changed written at once, rather than once the delay is over.
    #[cfg(debug_assertions)]
    pub(crate) fn visit(self: &Arc<Persister>) -> settle::Came<'static> {
        let pending = self.pending();
        let asked = self.round.ask(false);
        self.woken.notify_all();
        drop(pending);
        let persister = Arc::clone(self);
        Box::new(move || persister.round.came_round(asked))
    }

    /// Restoring is over, so the session now holds everything the file did.
    pub(crate) fn arm(&self) {
        let mut pending = self.pending();
        if pending.phase == Phase::Restoring {
            pending.phase = Phase::Writing;
            self.woken.notify_all();
        }
    }

    /// Writes nothing until [`Persister::resume`], once any write under way has finished: the
    /// daemon taking over writes the file from when it serves. False when that write was still
    /// under way after `within`, and the file may yet be written by this daemon.
    pub(crate) fn pause(&self, within: Duration) -> bool {
        let mut pending = self.pending();
        if pending.phase != Phase::Writing {
            return true;
        }
        pending.phase = Phase::Paused;
        let (_pending, waited) = self
            .woken
            .wait_timeout_while(pending, within, |pending| pending.writing)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }

    /// Writes again after a handoff that failed, and writes what changed meanwhile.
    pub(crate) fn resume(&self) {
        let mut pending = self.pending();
        if pending.phase == Phase::Paused {
            pending.phase = Phase::Writing;
            pending.changed.get_or_insert_with(clock::machine_now);
            self.woken.notify_all();
        }
    }

    /// Writes nothing more this run, since the file holds something this daemon could not
    /// bring back and could not keep elsewhere.
    pub(crate) fn off(&self) {
        let mut pending = self.pending();
        pending.phase = Phase::Off;
        self.woken.notify_all();
    }

    /// False once this persister will never write again this run, as one that is off.
    pub(crate) fn saving(&self) -> bool {
        self.pending().phase != Phase::Off
    }

    /// The file this persister writes.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The daemon is stopping, and this is the state to leave behind: what it held before it
    /// closed anything. Only the first call counts.
    pub(crate) fn stopping(&self, state: State) {
        let mut pending = self.pending();
        match pending.phase {
            Phase::Writing => {
                pending.phase = Phase::Stopping;
                pending.last = Some(state);
            }
            Phase::Restoring | Phase::Paused => {
                pending.phase = Phase::Stopped;
                log::warn(
                    "daemon.state.not_saved",
                    fields! {
                        "path" => self.path.display(),
                        "impact" => "the daemon stopped before every saved tab was back, or while \
                                     handing its panes over, so it saves nothing; the file keeps \
                                     what was last saved, and loses what changed since",
                        "check" => "a daemon.state.* record before this one, if restoring was \
                                    stuck or failed",
                    },
                );
            }
            Phase::Stopping | Phase::Stopped | Phase::Off => return,
        }
        self.woken.notify_all();
    }

    /// Waits for the state handed to [`Persister::stopping`] to be written, at most `within`.
    pub(crate) fn wait_until_stopped(&self, within: Duration) {
        let pending = self.pending();
        let _ = self
            .woken
            .wait_timeout_while(pending, within, |pending| pending.phase == Phase::Stopping);
    }

    /// Writes whatever `copy` takes out of the session, a second after each change, until the
    /// daemon stops.
    fn run(&self, copy: impl Fn() -> Copied, collect: impl Fn(&State, bool)) {
        let mut written = Vec::new();
        let mut kept_history = None;
        let mut expiry: Option<Moment> = None;
        let mut retry: Option<Instant> = None;
        let mut failed = 0;
        let mut pending = self.pending();
        loop {
            let begun = self.round.begin();
            match pending.phase {
                Phase::Stopping => {
                    let last = pending.last.take();
                    drop(pending);
                    if let Some(mut last) = last
                        && self.write_if_changed(&mut last, &mut written) == Wrote::Durable
                    {
                        self.collect_work_history(&last, &mut None);
                    }
                    self.pending().phase = Phase::Stopped;
                    self.woken.notify_all();
                    return;
                }
                Phase::Stopped | Phase::Off => return,
                Phase::Restoring | Phase::Paused => {
                    self.round.end(begun);
                    pending = self.woken.wait(pending).unwrap_or_else(PoisonError::into_inner);
                    continue;
                }
                Phase::Writing => {}
            }
            let delay = if self.round.is_wanted() { Duration::ZERO } else { DELAY };
            let changed = pending.changed.map(|changed| changed + delay);
            let now = clock::both();
            let left = changed
                .into_iter()
                .chain(retry)
                .map(|due| due.saturating_duration_since(now.machine))
                .chain(expiry.map(|due| clock::nap(due.saturating_duration_since(now.daemon))))
                .min();
            if left.is_none_or(|left| !left.is_zero()) {
                self.round.end(begun);
            }
            let Some(left) = left else {
                pending = self.woken.wait(pending).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            if !left.is_zero() {
                pending = self
                    .woken
                    .wait_timeout(pending, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            pending.changed = None;
            pending.writing = true;
            drop(pending);
            let mut copied = copy();
            (expiry, retry) = (None, None);
            if let Copied::State(state, due) = &mut copied {
                let wrote = self.write_if_changed(state, &mut written);
                if wrote == Wrote::Durable {
                    self.collect_work_history(state, &mut kept_history);
                } else if wrote == Wrote::Failed {
                    kept_history = None;
                }
                failed = if wrote == Wrote::Failed { failed + 1 } else { 0 };
                retry = (1..=RETRIES)
                    .contains(&failed)
                    .then(|| clock::machine_now() + RETRY_AFTER * 2_u32.pow(failed - 1));
                expiry = state.closed_expiry().into_iter().chain(*due).min();
                collect(state, wrote == Wrote::Durable);
            }
            pending = self.pending();
            pending.writing = false;
            self.woken.notify_all();
            match copied {
                // What the daemon held before it began to stop is the state to leave, and it
                // was handed over in the same hold of the session's lock that this copy saw.
                Copied::State(..) | Copied::Stopping => {}
                Copied::Gone => return,
            }
        }
    }

    /// Writes `state` unless it is exactly what was written last: a title changing moves no
    /// byte of the file, and costs no write. Never a state this daemon's next start would refuse:
    /// that would lose every tab, where keeping the last file loses only the latest change.
    fn write_if_changed(&self, state: &mut State, written: &mut Vec<u8>) -> Wrote {
        if let Err(why) = validate(state) {
            log::error(
                "daemon.state.invalid",
                fields! {
                    "why" => why,
                    "impact" => "this change is not written down; the file keeps the last state \
                                 that was",
                    "check" => "this is a bug: the session holds a state its own restart would \
                                refuse",
                },
            );
            return Wrote::Refused;
        }
        let work = match state.write_work_history(&self.path) {
            Ok(writes) => writes,
            Err(error) => return self.write_failed(&error, written),
        };
        let bytes = match serde_json::to_vec_pretty(state) {
            Ok(mut bytes) => {
                bytes.push(b'\n');
                bytes
            }
            Err(error) => {
                log::error(
                    "daemon.state.unencodable",
                    fields! {
                        "error" => error,
                        "impact" => "this change is not written down",
                        "check" => "this is a bug: every state the session holds should encode",
                    },
                );
                return Wrote::Refused;
            }
        };
        if bytes == *written {
            return Wrote::Durable;
        }
        match write(&self.path, &bytes) {
            Ok(()) => {
                for work in work {
                    work.confirm();
                }
                *written = bytes;
                #[cfg(test)]
                poison::lock(&self.writes, "daemon.persist.writes").push(state.clone());
                Wrote::Durable
            }
            Err(error) => self.write_failed(&error, written),
        }
    }

    fn collect_work_history(&self, state: &State, previous: &mut Option<HashSet<String>>) {
        let mut kept: HashSet<String> = state.post_log_ids().map(str::to_owned).collect();
        kept.extend(state.reopening_work_logs.iter().filter_map(|snapshot| snapshot.id()));
        if previous.as_ref() == Some(&kept) {
            return;
        }
        if let Err(error) = collect_work_history(&self.path, kept.clone()) {
            log::warn(
                "daemon.state.work_history_collection_failed",
                fields! { "path" => self.path.display(), "error" => error },
            );
        } else {
            *previous = Some(kept);
        }
    }

    fn write_failed(&self, error: &std::io::Error, written: &mut Vec<u8>) -> Wrote {
        written.clear();
        log::warn(
            "daemon.state.not_written",
            fields! {
                "path" => self.path.display(),
                "error" => error,
                "impact" => "a restart before the next write succeeds brings back the tabs \
                             as they were at the last one",
                "check" => "whether the disk is full or the directory is writable; the \
                            daemon tries again by itself a few times, and at the next \
                            change",
            },
        );
        Wrote::Failed
    }
}

fn collect_work_history(path: &Path, mut kept: HashSet<String>) -> std::io::Result<()> {
    let directory = crate::post_history::directory(path);
    match std::fs::symlink_metadata(&directory) {
        Ok(metadata) if !metadata.is_dir() => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    for (backup, _) in recovery_files(path)? {
        let Loaded::State(state) = load_recorded_state(&backup) else { return Ok(()) };
        kept.extend(state.post_log_ids().map(str::to_owned));
    }
    crate::post_history::collect(&directory, &kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Axis;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path =
                std::env::temp_dir().join(format!("zeno-persist-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("daemon.state.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_uncommitted_post_history_tail_leaves_the_previous_membership() {
        use crate::episodes::Post;
        use crate::post_history::{Log, read};

        let scratch = Scratch::new("post-history-tail");
        let path = scratch.file();
        let first = Post { group: "pair".into(), number: 12 };
        let earlier = Post { group: "pair".into(), number: 7 };
        let log = Log::default();
        log.changed(first.clone(), true);
        let staged = log.snapshot().unwrap().stage(&path).unwrap();
        let durable = staged.after.clone();
        staged.confirm();

        log.changed(first.clone(), false);
        log.changed(earlier.clone(), true);
        let interrupted = log.snapshot().unwrap().stage(&path).unwrap();
        let after = read(&path, &interrupted.after).unwrap();
        assert!(!after.has(&first) && after.has(&earlier));
        let restored = read(&path, &durable).unwrap();
        assert!(restored.has(&first) && !restored.has(&earlier));

        let log = Log::open(Some(durable.clone()), &restored);
        let retry = Post { group: "pair".into(), number: 5 };
        log.changed(retry.clone(), true);
        let retried = log.snapshot().unwrap().stage(&path).unwrap();
        let contents = read(&path, &retried.after).unwrap();
        assert!(contents.has(&first) && contents.has(&retry) && !contents.has(&earlier));
        assert!(read(&path, &durable).unwrap().has(&first));
    }

    #[test]
    fn a_post_counted_during_a_save_is_written_by_the_next_save() {
        use crate::episodes::Post;
        use crate::post_history::{Log, read};

        let scratch = Scratch::new("post-history-snapshot");
        let path = scratch.file();
        let first = Post { group: "pair".into(), number: 4 };
        let later = Post { group: "pair".into(), number: 9 };
        let log = Log::default();
        log.changed(first.clone(), true);
        let snapshot = log.snapshot().unwrap();
        log.changed(later.clone(), true);

        let staged = snapshot.stage(&path).unwrap();
        let used = read(&path, &staged.after).unwrap();
        assert!(used.has(&first) && !used.has(&later));
        staged.confirm();

        let staged = log.snapshot().unwrap().stage(&path).unwrap();
        let used = read(&path, &staged.after).unwrap();
        assert!(used.has(&first) && used.has(&later));
    }

    #[test]
    fn an_adopted_work_log_writes_pending_changes_after_its_committed_prefix() {
        use crate::episodes::Post;
        use crate::post_history::{Log, read};

        let scratch = Scratch::new("post-history-handoff");
        let path = scratch.file();
        let first = Post { group: "pair".into(), number: 4 };
        let later = Post { group: "pair".into(), number: 9 };
        let log = Log::default();
        log.changed(first.clone(), true);
        let staged = log.snapshot().unwrap().stage(&path).unwrap();
        let committed = staged.after.clone();
        staged.confirm();
        log.changed(first.clone(), false);
        log.changed(later.clone(), true);

        let handed = log.snapshot().unwrap().handoff().unwrap();
        let adopted = handed.adopt(&path).unwrap();
        let staged = adopted.snapshot().unwrap().stage(&path).unwrap();
        assert_eq!(staged.after.id, committed.id);
        let prior = read(&path, &committed).unwrap();
        assert!(prior.has(&first) && !prior.has(&later));
        let current = read(&path, &staged.after).unwrap();
        assert!(!current.has(&first) && current.has(&later));
    }

    #[test]
    fn work_history_collection_keeps_logs_named_by_recovery_copies() {
        let scratch = Scratch::new("post-history-recovery");
        let path = scratch.file();
        let directory = crate::post_history::directory(&path);
        std::fs::create_dir(&directory).unwrap();
        let fixture = fixture("state-v6-work-history.json");
        let kept = directory.join("work_history_fixture_1.jsonl");
        let unused = directory.join("work_history_fixture_2.jsonl");
        std::fs::copy(
            crate::post_history::directory(&fixture).join(kept.file_name().unwrap()),
            &kept,
        )
        .unwrap();
        std::fs::copy(&kept, &unused).unwrap();
        let recovery = path.with_extension("json.unrestored-1");
        std::fs::copy(fixture, &recovery).unwrap();

        collect_work_history(&path, HashSet::new()).unwrap();
        assert!(kept.exists());
        assert!(!unused.exists());

        std::fs::remove_file(recovery).unwrap();
        collect_work_history(&path, HashSet::new()).unwrap();
        assert!(!kept.exists());
    }

    fn pane(name: &str) -> Pane {
        Pane {
            name: name.to_string(),
            quick_terminal: false,
            show_in_sidebar: None,
            label: None,
            color: None,
            label_from_session: false,
            callsign: Some(format!("word-{name}")),
            cwd: PathBuf::from("/tmp"),
            grid: Some(Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
            canvas: None,
            conversation: None,
            rows: None,
            typed: None,
            resume: None,
            program_resume: None,
            crash_resume: None,
            quiet: false,
            parent: None,
            parent_closed: false,
            quiet_before_orphaned: None,
            plugin_settings: BTreeMap::new(),
            kept_after_parent_closed: false,
            hidden_from: None,
            window_float: None,
            window_float_rev: 0,
            context_generation: 3,
            episodes: crate::episodes::Saved::default(),
        }
    }

    fn state() -> State {
        State {
            work_history_unreadable: false,
            reopening_work_logs: Vec::new(),
            version: 1,
            daemon: "test".to_string(),
            settings: proto::Settings {
                palette: Some(proto::Palette { entries: vec![0x10_20_30], ..Default::default() }),
                ..Default::default()
            },
            tabs: vec![Tab {
                name: "t1".to_string(),
                label: proto::Label { text: Some("work".to_string()), generation: 2 },
                color: None,
                zoomed: Some("p2".to_string()),
                zoomed_panes: Vec::new(),
                layout: Layout {
                    root: Some(Node::Split {
                        axis: Axis::Columns,
                        ratio: 0.3,
                        first: Box::new(Node::Pane("p1".to_string())),
                        second: Box::new(Node::Pane("p2".to_string())),
                    }),
                    ..Layout::default()
                },
                hidden: false,
                helpers_of: None,
                layout_generation: 0,
                local_float_revision: 0,
            }],
            panes: vec![Pane { label: Some("A".to_string()), ..pane("p1") }, pane("p2")],
            released_callsigns: vec!["otter".to_string()],
            pane_operations: Vec::new(),
            closed_panes: Vec::new(),
        }
    }

    fn written(scratch: &Scratch, state: &State) {
        write(&scratch.file(), &serde_json::to_vec_pretty(state).unwrap()).unwrap();
    }

    #[test]
    fn a_state_reads_back_as_it_was_written() {
        let scratch = Scratch::new("round-trip");
        written(&scratch, &state());
        assert_eq!(load(&scratch.file()), Loaded::State(Box::new(state())));
    }

    #[test]
    fn a_write_cut_off_before_its_rename_leaves_the_last_state_readable() {
        let scratch = Scratch::new("cut-off");
        written(&scratch, &state());
        write_temporary(&scratch.file(), b"{\"version\": 1, \"tabs\": [{\"tab\"").unwrap();
        assert_eq!(load(&scratch.file()), Loaded::State(Box::new(state())));
        let mut next = state();
        next.tabs[0].label.generation = 3;
        written(&scratch, &next);
        assert_eq!(
            load(&scratch.file()),
            Loaded::State(Box::new(next)),
            "the leftover is written over"
        );
    }

    #[test]
    fn a_file_takes_version_2_only_once_a_tab_holds_another_machines_pane() {
        let mut state = state();
        assert_eq!(
            state.version_for_contents(),
            1,
            "a daemon from before version 2 can still read it"
        );
        let root = &mut state.tabs[0].layout.root;
        *root = Some(Node::Split {
            axis: Axis::Columns,
            ratio: 0.5,
            first: Box::new(root.take().unwrap()),
            second: Box::new(Node::Foreign { pane: "x".to_string(), daemon: "devenv".to_string() }),
        });
        assert_eq!(state.version_for_contents(), 2);
    }

    #[test]
    fn a_version_1_file_holding_another_machines_pane_is_damaged() {
        let bytes = std::fs::read(fixture("state-v2-foreign-leaves.json")).unwrap();
        assert!(matches!(parse(&bytes), Loaded::State(_)));
        let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        json["version"] = 1.into();
        let relabelled = serde_json::to_vec(&json).unwrap();
        assert!(matches!(parse(&relabelled), Loaded::Corrupt(_)));
    }

    #[test]
    fn a_newer_daemons_file_is_told_apart_from_a_damaged_one() {
        let scratch = Scratch::new("newer");
        let newer = VERSION + 1;
        std::fs::write(
            scratch.file(),
            format!(r#"{{"version": {newer}, "something": "else entirely"}}"#),
        )
        .unwrap();
        assert_eq!(load(&scratch.file()), Loaded::Newer(newer));
        std::fs::write(scratch.file(), b"{\"version\": 1, \"tabs\": 3").unwrap();
        assert!(matches!(load(&scratch.file()), Loaded::Corrupt(_)));
        std::fs::write(scratch.file(), b"not json").unwrap();
        assert!(matches!(load(&scratch.file()), Loaded::Corrupt(_)));
        assert_eq!(load(&scratch.0.join("absent")), Loaded::Nothing);
    }

    /// The stop takes the session's lock to hand over what it held and close every tab; a write
    /// that fell due meanwhile gets the lock next and must not write the closed session, even
    /// for the moment before the handed-over state replaces it.
    #[test]
    fn a_write_due_as_the_daemon_stops_never_writes_the_closed_session() {
        let scratch = Scratch::new("stopping");
        let persister = Persister::new(scratch.file(), false);
        persister.arm();
        persister.changed();
        // The session: whether it has begun to stop, and what it holds.
        let session = Arc::new(Mutex::new((false, state())));
        let (writing, held) = (Arc::clone(&persister), Arc::clone(&session));
        let thread = std::thread::spawn(move || {
            writing.run(
                || {
                    let mut session = held.lock().unwrap();
                    if !session.0 {
                        // The stop ran first: `close_everything`.
                        writing.stopping(session.1.clone());
                        session.0 = true;
                        session.1.tabs.clear();
                        session.1.panes.clear();
                    }
                    if session.0 {
                        Copied::Stopping
                    } else {
                        Copied::State(Box::new(session.1.clone()), None)
                    }
                },
                |_, _| {},
            );
        });
        thread.join().unwrap();
        assert_eq!(*persister.writes.lock().unwrap(), [state()], "only what it held");
    }

    #[test]
    fn a_copy_that_fails_leaves_nothing_half_written() {
        let dir = std::env::temp_dir().join(format!("zeno-copy-as-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in-the-way")).unwrap();
        std::fs::write(dir.join("in-the-way").join("file"), "").unwrap();
        let file = dir.join("state.json");
        std::fs::write(&file, "{}").unwrap();

        assert!(copy_as(&file, &dir.join("in-the-way")).is_err());
        assert!(!dir.join("state.json.copying").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pause_says_so_when_a_write_under_way_does_not_finish() {
        let persister = Persister::new(PathBuf::from("/nonexistent/state.json"), false);
        persister.arm();
        assert!(persister.pause(Duration::from_millis(10)), "nothing under way");
        persister.resume();
        persister.pending().writing = true;
        assert!(!persister.pause(Duration::from_millis(50)), "a write that did not finish");
    }

    /// While saved tabs are coming back the session holds less than the file, so a change
    /// long overdue writes nothing until restoring ends, and then writes at once.
    #[test]
    fn nothing_is_written_until_restoring_ends() {
        let scratch = Scratch::new("restoring");
        let persister = Persister::new(scratch.file(), false);
        persister.changed();
        persister.pending().changed = Instant::now().checked_sub(DELAY * 2);
        let writing = Arc::clone(&persister);
        let thread = std::thread::spawn(move || {
            writing.run(|| Copied::State(Box::new(state()), None), |_, _| {});
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(persister.writes.lock().unwrap().is_empty(), "written while restoring");
        persister.arm();
        let deadline = Instant::now() + Duration::from_secs(5);
        while persister.writes.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "never written once armed");
            std::thread::sleep(Duration::from_millis(10));
        }
        persister.stopping(state());
        thread.join().unwrap();
    }

    #[test]
    fn a_state_the_next_start_would_refuse_is_never_written() {
        let scratch = Scratch::new("invalid");
        let persister = Persister::new(scratch.file(), false);
        let mut invalid = state();
        invalid.tabs[0].zoomed = Some("p9".to_string());
        persister.write_if_changed(&mut invalid, &mut Vec::new());
        assert_eq!(load(&scratch.file()), Loaded::Nothing, "the last file stays");
    }

    /// Every fixture, and the settings it holds at something other than their defaults. Each
    /// setting is held by exactly one, the first written after it was added.
    const FIXTURES: [(&str, &[&str]); 26] = [
        ("state-v1.json", &["shell", "scrollback_bytes", "palette", "clipboard_write", "cursor"]),
        ("state-v1-scroll-multiplier.json", &["scroll_multiplier"]),
        ("state-v1-name-sessions.json", &["name_sessions"]),
        ("state-v1-human-name.json", &["human_name"]),
        // No setting since compaction's thresholds became the `compaction` plugin's settings.
        ("state-v1-compact-at.json", &[]),
        // Also the first to hold a pane's resume.
        ("state-v1-resume-agents.json", &["resume_agents"]),
        // No setting: the first to hold a hidden tab and a quiet pane.
        ("state-v1-hidden-quiet.json", &[]),
        // No setting: the first to hold a helper's parent.
        ("state-v1-helpers.json", &[]),
        // No setting: the first to hold a helper whose parent has closed.
        ("state-v1-maker-closed.json", &[]),
        // No setting: the first to hold a tab made for a parent's helpers.
        ("state-v1-helpers-tab.json", &[]),
        // No setting: version 2, the first to hold a pane on another machine and a tab's layout
        // generation (MIP-8, Fencil: spanning-tab-replicated-tree-with-foreign-leaves).
        ("state-v2-foreign-leaves.json", &[]),
        // Also the first to hold closed panes a reopen can bring back, and a helper's quiet from
        // before its parent closed.
        ("state-v2-reopen-closed.json", &["reopen_closed_minutes"]),
        // No setting since compaction's thresholds became the `compaction` plugin's settings,
        // and a pane's own its plugin settings.
        ("state-v2-compaction.json", &[]),
        ("state-v3-canvas.json", &[]),
        ("state-v4-conversation.json", &[]),
        ("state-v5-floating.json", &[]),
        ("state-v6-work-history.json", &[]),
        ("state-v1-program-resume.json", &[]),
        ("state-v6-persist-scrollback.json", &["persist_scrollback"]),
        ("state-v6-telemetry.json", &["telemetry"]),
        ("state-v7-multi-pane-zoom.json", &[]),
        ("state-v8-quick-terminal.json", &[]),
        ("state-v9-window-float.json", &[]),
        ("state-v9-open-urls.json", &["open_urls"]),
        ("state-v9-callsign-pool.json", &["callsign_pool"]),
        ("state-v11-rows.json", &[]),
    ];

    #[test]
    fn a_type_uses_version_eleven_only_while_a_pane_needs_one_to_come_back() {
        let Loaded::State(mut state) = load(&fixture("state-v11-rows.json")) else {
            panic!("the version 11 fixture does not load");
        };
        let saved = state.panes[0].typed.clone().unwrap();
        assert_eq!(saved.identity.name, "files.browser");
        assert_eq!(
            (&saved.args["path"], &saved.fields["at"]),
            (&"/tmp".into(), &"/tmp/notes".into())
        );
        assert_eq!(saved.focus.as_deref(), Some("list"));
        assert_eq!(state.version_for_contents(), 11);
        assert!(validate(&state).is_ok());

        state.version = 10;
        assert!(validate(&state).is_err());
        state.version = 11;
        state.panes[0].typed = None;
        assert!(validate(&state).is_err(), "rows with nothing to draw them were accepted");
        state.panes[0].typed = Some(saved.clone());
        state.panes[0].grid = state.panes[0].rows.as_ref().map(|rows| rows.grid);
        assert!(validate(&state).is_err(), "rows with a shell's grid were accepted");

        // A shell of a plugin's type needs the format as much as rows do.
        state.panes[0].rows = None;
        state.panes[0].cwd = PathBuf::from("/tmp");
        assert!(validate(&state).is_ok());
        assert_eq!(state.version_for_contents(), 11);
        state.panes[0].typed = None;
        assert_eq!(state.version_for_contents(), 1);
        let encoded = serde_json::to_value(&state.panes[0]).unwrap();
        assert!(encoded.get("type").is_none() && encoded.get("rows").is_none());
    }

    #[test]
    fn multi_pane_zoom_uses_version_seven_only_while_it_needs_it() {
        let loaded = load(&fixture("state-v7-multi-pane-zoom.json"));
        let Loaded::State(mut state) = loaded else {
            panic!("version 7 fixture does not load: {loaded:?}");
        };
        assert_eq!(state.version_for_contents(), 7);
        assert_eq!(state.tabs[0].zoomed(), ["p2", "p1"]);

        state.version = 6;
        assert!(validate(&state).is_err());
        state.version = 7;
        state.tabs[0].zoomed = Some("p2".to_string());
        assert!(validate(&state).is_err());
        state.tabs[0].zoomed = None;
        for invalid in [&["p1", "p1"][..], &["p1", "missing"], &["p1"], &["p1", "p2", "p3"]] {
            state.tabs[0].zoomed_panes = invalid.iter().map(ToString::to_string).collect();
            assert!(validate(&state).is_err(), "{invalid:?} was accepted");
        }

        state.tabs[0].set_zoom(vec!["p2".to_string()]);
        assert_eq!(state.version_for_contents(), 1);
        let encoded = serde_json::to_value(&state.tabs[0]).unwrap();
        assert_eq!(encoded["zoomed"], "p2");
        assert!(encoded.get("zoomed_panes").is_none());
    }

    #[test]
    fn the_quick_terminal_uses_version_eight_only_while_it_exists() {
        let loaded = load(&fixture("state-v8-quick-terminal.json"));
        let Loaded::State(mut state) = loaded else {
            panic!("version 8 fixture does not load: {loaded:?}");
        };
        assert!(state.panes[0].quick_terminal);
        assert_eq!(state.version_for_contents(), 8);

        state.version = 7;
        assert!(validate(&state).is_err());
        state.version = 8;
        state.tabs[0].hidden = false;
        assert!(validate(&state).is_err());
        state.tabs[0].hidden = true;
        assert!(validate(&state).is_ok());

        state.panes[0].quick_terminal = false;
        assert_eq!(state.version_for_contents(), 1);
        let encoded = serde_json::to_value(&state.panes[0]).unwrap();
        assert!(encoded.get("quick_terminal").is_none());
    }

    #[test]
    fn a_window_float_uses_version_nine_only_while_a_pane_floats_over_a_window() {
        let loaded = load(&fixture("state-v9-window-float.json"));
        let Loaded::State(mut state) = loaded else {
            panic!("version 9 fixture does not load: {loaded:?}");
        };
        assert_eq!(state.panes[1].window_float.as_ref().unwrap().window_id, "window-1");
        assert_eq!((state.panes[0].window_float_rev, state.panes[1].window_float_rev), (2, 3));
        assert_eq!(state.version_for_contents(), 9);

        state.version = 8;
        assert!(validate(&state).is_err());
        state.version = 9;
        state.tabs[1].hidden = false;
        assert!(validate(&state).is_err(), "a float in a shown tab was accepted");
        state.tabs[1].hidden = true;
        state.panes[1].window_float_rev = 0;
        assert!(validate(&state).is_err(), "a float with no rev was accepted");
        state.panes[1].window_float_rev = 3;
        assert!(validate(&state).is_ok());

        // The rev alone needs no newer format: a daemon that does not know it drops it.
        state.panes[1].window_float = None;
        assert_eq!(state.version_for_contents(), 1);
        let encoded = serde_json::to_value(&state.panes[1]).unwrap();
        assert!(encoded.get("window_float").is_none());
        assert_eq!(encoded["window_float_rev"], 3);
    }

    #[test]
    fn quick_terminal_and_multi_pane_zoom_survive_in_the_same_file() {
        let Loaded::State(mut state) = load(&fixture("state-v7-multi-pane-zoom.json")) else {
            panic!("the version 7 fixture did not load");
        };
        let quick = std::fs::read_to_string(fixture("state-v8-quick-terminal.json")).unwrap();
        let quick = quick.replace("\"p1\"", "\"p4\"").replace("\"t1\"", "\"t2\"");
        let Loaded::State(mut quick) = parse(quick.as_bytes()) else {
            panic!("the version 8 fixture did not parse");
        };
        state.tabs.append(&mut quick.tabs);
        state.panes.append(&mut quick.panes);
        state.version = state.version_for_contents();
        assert_eq!(state.version, 8);
        let encoded = serde_json::to_vec(&state).unwrap();
        let Loaded::State(mut restored) = parse(&encoded) else {
            panic!("the combined version 8 state did not parse");
        };
        assert!(restored.panes[3].quick_terminal);
        assert_eq!(restored.tabs[0].zoomed(), ["p2", "p1"]);
        restored.panes.pop();
        restored.tabs.pop();
        assert_eq!(restored.version_for_contents(), 7);
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    /// The state `tests/fixtures/state-v1.json` holds: every setting other than its default, a
    /// zoomed split each way and labels. Frozen with the file, so it shares nothing with the
    /// other tests' states.
    #[allow(
        clippy::needless_update,
        reason = "a setting added later compiles here, and takes its default as the file does"
    )]
    fn fixture_v1() -> State {
        let pane = |name: &str, label: Option<&str>| Pane {
            label: label.map(str::to_string),
            callsign: None,
            context_generation: 0,
            ..pane(name)
        };
        let split = |axis, ratio, first: &str, second: &str| Node::Split {
            axis,
            ratio,
            first: Box::new(Node::Pane(first.to_string())),
            second: Box::new(Node::Pane(second.to_string())),
        };
        State {
            work_history_unreadable: false,
            reopening_work_logs: Vec::new(),
            version: 1,
            daemon: "0.9.0".to_string(),
            settings: proto::Settings {
                shell: Some(proto::Shell {
                    command: Some("/bin/zsh".to_string()),
                    mode: proto::ShellMode::NonLogin.into(),
                    ..Default::default()
                }),
                scrollback_bytes: Some(5_000_000),
                palette: Some(proto::Palette {
                    entries: vec![0x10_20_30, 0xc0_40_40],
                    foreground: 0xdd_dd_dd,
                    background: 0x11_11_11,
                    cursor: Some(0xff_00_ff),
                    scheme: proto::ColorScheme::Dark.into(),
                    ..Default::default()
                }),
                clipboard_write: Some(false),
                cursor: Some(proto::Cursor {
                    style: proto::CursorStyle::Bar.into(),
                    blink: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            },
            tabs: vec![
                Tab {
                    name: "t1".to_string(),
                    label: proto::Label { text: Some("work".to_string()), generation: 2 },
                    color: None,
                    zoomed: Some("p2".to_string()),
                    zoomed_panes: Vec::new(),
                    layout: Layout {
                        root: Some(split(Axis::Columns, 0.3, "p1", "p2")),
                        ..Layout::default()
                    },
                    hidden: false,
                    helpers_of: None,
                    layout_generation: 0,
                    local_float_revision: 0,
                },
                Tab {
                    name: "t2".to_string(),
                    label: proto::Label { text: None, generation: 1 },
                    color: None,
                    zoomed: None,
                    zoomed_panes: Vec::new(),
                    layout: Layout {
                        root: Some(split(Axis::Rows, 0.6, "p3", "p4")),
                        ..Layout::default()
                    },
                    hidden: false,
                    helpers_of: None,
                    layout_generation: 0,
                    local_float_revision: 0,
                },
            ],
            panes: vec![
                pane("p1", Some("A")),
                pane("p2", None),
                pane("p3", None),
                pane("p4", Some("B")),
            ],
            released_callsigns: Vec::new(),
            pane_operations: Vec::new(),
            closed_panes: Vec::new(),
        }
    }

    /// A file an earlier daemon wrote is read as it was meant, whatever has changed since. A
    /// field added since takes its default here as it does in the file.
    #[test]
    fn a_version_1_file_reads_as_it_was_written() {
        assert_eq!(load(&fixture("state-v1.json")), Loaded::State(Box::new(fixture_v1())));
    }

    /// Whatever a fixture says survives reading it and writing it again, under the same names:
    /// a field renamed or retyped since would be missing or different.
    #[test]
    fn every_fixture_reads_back_everything_it_holds() {
        fn within(held: &serde_json::Value, read: &serde_json::Value, at: &str) {
            match (held, read) {
                (serde_json::Value::Object(held), serde_json::Value::Object(read)) => {
                    for (key, value) in held {
                        let path = format!("{at}.{key}");
                        within(value, read.get(key).unwrap_or(&serde_json::Value::Null), &path);
                    }
                }
                (serde_json::Value::Array(held), serde_json::Value::Array(read))
                    if held.len() == read.len() =>
                {
                    for (index, (held, read)) in held.iter().zip(read).enumerate() {
                        within(held, read, &format!("{at}[{index}]"));
                    }
                }
                // A ratio is an f32, which reads back as the nearest f64 to it.
                (serde_json::Value::Number(held), serde_json::Value::Number(read)) => {
                    let (held, read) = (held.as_f64().unwrap(), read.as_f64().unwrap());
                    assert!((held - read).abs() < 1e-6, "{at} reads back as {read}, not {held}");
                }
                _ => assert_eq!(held, read, "{at} reads back differently"),
            }
        }
        /// What no daemon reads any more, deliberately: compaction's thresholds, which became
        /// the `compaction` plugin's settings, and a pane's own, which its plugin settings
        /// replaced. A file that holds them still loads, without them.
        const DROPPED: [&str; 3] = ["compact_at", "compaction_rules", "compaction"];
        fn without_dropped(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Object(map) => {
                    map.retain(|key, _| !DROPPED.contains(&key.as_str()));
                    map.values_mut().for_each(without_dropped);
                }
                serde_json::Value::Array(items) => items.iter_mut().for_each(without_dropped),
                _ => {}
            }
        }
        for (name, _) in FIXTURES {
            let bytes = std::fs::read(fixture(name)).unwrap();
            let mut held: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            without_dropped(&mut held);
            let Loaded::State(state) = load(&fixture(name)) else { panic!("{name} does not load") };
            within(&held, &serde_json::to_value(state).unwrap(), name);
        }
    }

    /// A setting a fixture holds at its default would read back as the default after a rename,
    /// and pass.
    #[test]
    fn every_fixture_holds_its_settings_at_something_other_than_their_defaults() {
        let default = serde_json::to_value(proto::Settings::default()).unwrap();
        for (name, settings) in FIXTURES {
            let Loaded::State(state) = load(&fixture(name)) else { panic!("{name} does not load") };
            let held = serde_json::to_value(state.settings).unwrap();
            for setting in settings {
                assert!(default.get(setting).is_some(), "{setting} is not a setting");
                assert_ne!(
                    held.get(setting),
                    default.get(setting),
                    "{name} leaves {setting} at its default"
                );
            }
        }
    }

    /// A setting added to the protocol is saved, so a restart must keep it, and nothing proves
    /// it does until a fixture holds it. That is a new fixture, never an edit to a frozen one.
    #[test]
    fn every_setting_is_held_by_a_fixture() {
        let default = serde_json::to_value(proto::Settings::default()).unwrap();
        let held: Vec<&str> =
            FIXTURES.iter().flat_map(|(_, settings)| settings.iter().copied()).collect();
        for setting in default.as_object().unwrap().keys() {
            assert!(
                held.contains(&setting.as_str()),
                "no fixture holds {setting}: add one, a copy of the latest with {setting} set, to \
                 FIXTURES"
            );
        }
    }

    #[test]
    fn a_state_this_daemon_could_not_have_written_is_corrupt() {
        let corrupt = |change: fn(&mut State)| {
            let mut state = state();
            change(&mut state);
            validate(&state).expect_err("not a state a daemon writes")
        };
        corrupt(|state| state.tabs[0].name = "a tab".to_string());
        corrupt(|state| state.panes.push(pane("p3")));
        corrupt(|state| {
            state.panes.pop();
        });
        corrupt(|state| state.tabs.push(state.tabs[0].clone()));
        corrupt(|state| state.tabs[0].zoomed = Some("p9".to_string()));
        corrupt(|state| {
            if let Some(Node::Split { ratio, .. }) = &mut state.tabs[0].layout.root {
                *ratio = 1.5;
            }
        });
        corrupt(|state| state.panes[0].grid.as_mut().unwrap().cols = 0);
        corrupt(|state| {
            state.tabs[0].layout.root = Some(Node::Split {
                axis: Axis::Rows,
                ratio: 0.5,
                first: Box::new(Node::Pane("p1".to_string())),
                second: Box::new(Node::Pane("p1".to_string())),
            });
        });
    }

    #[test]
    fn bad_floating_placements_are_corrupt() {
        let read = || {
            let Loaded::State(state) = load(&fixture("state-v5-floating.json")) else {
                panic!("the floating state fixture must load");
            };
            state
        };
        let mut too_old = read();
        too_old.version = CONVERSATION_VERSION;
        assert!(validate(&too_old).unwrap_err().contains("state format 5"));

        let mut outside = read();
        outside.tabs[0].layout.floating[0].placement.bounds.x_fraction = 0.9;
        validate(&outside).expect_err("the float is partly outside the tab");

        let mut two_return_locations = read();
        let saved = &mut two_return_locations.closed_panes[0].tab;
        saved.neighbours = saved.floating.as_ref().unwrap().placement.tiled.clone();
        assert!(validate(&two_return_locations).unwrap_err().contains("two places to return"));
    }
}
