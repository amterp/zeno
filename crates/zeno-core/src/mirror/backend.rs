//! Zeno's nouns for what a session daemon holds.
//!
//! The daemon's own records, in the core's types: tabs that carry their pane tree and a
//! label with a generation, and panes that are whole records, facts and all (MIP-3, section 2).
//! The client translates its protocol into these, and the core depends on no daemon crate.

use std::collections::BTreeMap;

use crate::AgentState;
use crate::attention::HumanNotice;
use crate::pane_type::{Content, PaneType};

/// The ids are separate types because they are all short strings, and passing one where
/// another belongs is a lookup that quietly finds nothing. A pane that never appears is much
/// harder to debug than a type error.
macro_rules! id_type {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[doc = ""]
        #[doc = "Opaque: Zeno never parses it."]
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(id: impl Into<String>) -> $name {
                $name(id.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> $name {
                $name(id.to_string())
            }
        }

        // The owned half, which the name registry needs: it is generic over these types and
        // draws a `String` it then has to make an id of.
        impl From<String> for $name {
            fn from(id: String) -> $name {
                $name(id)
            }
        }
    };
}

pub(crate) use id_type;

id_type!(
    TabId,
    "Identifies one tab by its Zeno name (`t1w3r07bsd`), minted by Zeno and passed in the \
     request that makes it (see [`crate::names`]). A tab grouped across two machines is one \
     name held on both daemons."
);
id_type!(
    PaneId,
    "Identifies one pane by its Zeno name (`p1w3r07bsd`), minted by Zeno and passed in the \
     request that makes it, so the pane's process knows it from birth as `ZENO_PANE`."
);

/// A daemon-owned pane and what it holds.
#[derive(Debug, Clone, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "the daemon's record, one fact each")]
pub struct Pane {
    pub show_in_sidebar: Option<bool>,
    pub id: PaneId,
    pub quick_terminal: bool,
    /// The window the pane floats over, when it sits in no tab a window shows.
    pub window_float: Option<crate::window_float::FloatsOver>,
    /// The daemon's count of the decisions about whether the pane floats over a window.
    pub window_float_rev: u64,
    pub kind: PaneKind<crate::canvas::CanvasMetadata>,
    /// None for a pane that holds something this Zeno does not know, from a daemon that does not
    /// say its type.
    pub pane_type: Option<PaneType>,
    /// The tab whose tree holds this pane. The daemon's record does not carry it, so the
    /// mirror sets it from the tab trees it holds, and whatever a backend passes is replaced.
    pub tab: TabId,
    pub agent_state: AgentState,
    /// The agent stopped working or waiting on somebody, and no window with the keyboard has
    /// shown the pane since. The daemon's fact, cleared by a window reporting it seen; a pane
    /// carrying it is `done` (`crate::attention`).
    pub finished_unseen: bool,
    /// The harness the daemon recognized, if it recognized one. `None` is not
    /// `AgentState::Unknown`: a pane can run no agent at all and be perfectly idle.
    pub agent: Option<String>,
    /// Whether the daemon can compact that agent's context from its prompt, by the manifests it
    /// holds. False for a pane running no agent, and from a daemon older than the answer.
    pub compactable: bool,
    /// Whether it can clear that agent's context, on the same terms.
    pub clearable: bool,
    pub image_paste: bool,
    pub cwd: String,
    /// What a person called this pane, if anybody has. Durable identity: the daemon writes it
    /// down, so it comes back after a daemon restart.
    pub name: Option<String>,
    pub color: Option<String>,
    /// Its callsign (`otter`), which reaches it whatever it is named. No two live panes on one
    /// daemon share one. None from a daemon before callsigns.
    pub callsign: Option<String>,
    /// The names it was given before its present one, oldest first: what somebody still using an
    /// old one is answered with. Never its callsign, which survives a rename anyway.
    pub former_names: Vec<String>,
    /// What the program in the pane last called itself. Volatile status: a restart loses it,
    /// because the process that would set it again is new.
    pub title: Option<String>,
    /// The command the pane was started with, if it was started with one rather than a shell.
    pub command: Option<String>,
    /// What the agent in the pane has said about itself.
    pub facts: AgentFacts,
    /// Whether `agent_state` is the agent's own report rather than what the daemon read off its
    /// screen.
    pub reported: bool,
    /// Whether the daemon's rules have stopped reading this agent's screen, so that its state
    /// comes only from what the agent reports.
    pub unreadable: bool,
    pub prompt_covered_by: Option<String>,
    /// Why a wake for its agent is held at its prompt, in words, while one is.
    pub wake_held: Option<String>,
    /// Whether the agent reports itself through its harness's adapter, as its daemon judged it.
    pub adapter: Adapter,
    /// The pane's program has stopped reading its input, as its daemon measured it.
    pub unread_input: Option<UnreadInput>,
    /// What the code of the pane's type asks the person, while a window has the question. It is
    /// shown over the agent's state, which it leaves alone.
    pub asks: Option<PaneAsks>,
    /// Whether the person is told nothing about this pane: no banner, and no ask. Its state
    /// still shows. The daemon's fact, so every window agrees and it survives a restart.
    pub quiet: bool,
    /// The id the pane's agent reported for its session, which its harness's own commands name
    /// it by. None from a daemon too old to say.
    pub session: Option<String>,
    /// What the pane's daemon runs to start that session again after a restart.
    pub resume: Option<Resume>,
    /// What its daemon holds to type at the agent's next idle, empty prompt.
    pub compaction: PendingCompaction,
    /// The compaction thresholds applying to the pane, and what set each. None from a daemon
    /// that applies one percent to every pane and says nothing of it.
    pub thresholds: Option<crate::compaction::Applied>,
    /// The pane that made this one as its helper, which may be on another machine (MIP-7, Fencil:
    /// helper-relation-explicit-on-pane). The
    /// daemon's fact, set when the pane is made and never changed.
    pub parent: Option<PaneId>,
    /// Its parent has closed, here or on another machine, so it is no longer quiet on its parent's
    /// behalf (MIP-7, section 6; Fencil: helpers-close-with-maker). Set once by its daemon, never
    /// cleared.
    pub parent_closed: bool,
    /// When its daemon saw the agent enter the state [`Pane::state`] reads, in milliseconds
    /// since the Unix epoch by that daemon's clock. None when the daemon did not see it begin,
    /// as after a restart, or is too old to say.
    pub state_since_ms: Option<u64>,
    /// When its daemon saw the agent enter shown state `Idle` (after `waiting` and `done`
    /// overlays), in milliseconds since the Unix epoch by that daemon's clock. None when not
    /// shown idle or unknown.
    pub idle_since_ms: Option<u64>,
    /// When the pane last accepted interactive or programmatic input, in milliseconds since the
    /// Unix epoch by that daemon's clock. None until input is accepted.
    pub last_input_at_ms: Option<u64>,
    pub context_generation: u64,
    pub episodes: Box<PaneEpisodes>,
    pub state_source: &'static str,
    pub program_status: ProgramStatuses,
    pub decorations: Vec<PaneDecoration>,
    /// The names plugins marked it with, for their filters.
    pub tags: Vec<String>,
    pub type_facts: crate::pane_type::TypeFacts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneKind<C> {
    Unknown,
    Terminal,
    /// Drawn on the terminal grid by its type, with no program in it.
    Rows,
    Canvas(C),
    Conversation(crate::attention::ConversationTarget),
}

impl<C> PaneKind<C> {
    pub fn content(&self) -> Option<Content> {
        match self {
            Self::Unknown => None,
            Self::Terminal => Some(Content::Shell),
            Self::Rows => Some(Content::Rows),
            Self::Canvas(_) => Some(Content::Web),
            Self::Conversation(_) => Some(Content::Conversation),
        }
    }

    pub fn canvas(&self) -> Option<&C> {
        match self {
            Self::Canvas(canvas) => Some(canvas),
            _ => None,
        }
    }

    pub fn conversation(&self) -> Option<&crate::attention::ConversationTarget> {
        match self {
            Self::Conversation(conversation) => Some(conversation),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneEpisodes {
    pub turn: Option<PaneTurn>,
    pub work: Option<PaneWork>,
    pub rest: Option<PaneEpisode>,
    pub block: Option<PaneEpisode>,
    pub wait: Option<PaneWait>,
    pub orphan: Option<PaneOrphan>,
    pub crash: Option<PaneCrash>,
    pub in_reach: Option<bool>,
    pub compacting_itself: bool,
    pub pending: Vec<i32>,
    /// Whether the pane closes once its agent rests.
    pub closes_after_turn: bool,
    pub can: Option<PaneCan>,
    /// The close of this pane it was last reopened after, as its daemon numbers closes. A
    /// reopened pane keeps its id, and this tells it from the pane that closed. None for one
    /// never reopened, and from a daemon too old to say.
    pub reopened_after: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneEpisode {
    pub number: u64,
    pub since_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneTurn {
    pub number: u64,
    pub since_ms: u64,
    pub by: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneWork {
    pub number: u64,
    pub since_ms: u64,
    pub reported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneWait {
    pub number: u64,
    pub since_ms: u64,
    pub reason: String,
    pub source: i32,
    pub ends_on: Option<i32>,
    pub limit_ms: Option<u64>,
    pub ran_out: bool,
    pub deadline_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneOrphan {
    pub number: u64,
    pub since_ms: u64,
    pub parent: String,
    pub parent_label: Option<String>,
    pub parent_closing: u64,
    pub kept: bool,
}

/// An agent that ended abnormally in a pane nothing has started in since, as its daemon wrote
/// it down from the exit status its shell reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneCrash {
    pub number: u64,
    pub since_ms: u64,
    pub exit_status: i32,
    /// The signal that ended it (`SIGSEGV`), empty for a status of the agent's own.
    pub signal: String,
    /// The crash report the system wrote, empty when none was found.
    pub report_path: String,
    pub report_pending: bool,
    pub harness: String,
    /// Whether restarting the pane's agent can resume the session it reported.
    pub resumes: bool,
}

impl PaneCrash {
    /// How it ended, in a few words: `exit 139 (SIGSEGV)`.
    pub fn summary(&self) -> String {
        if self.signal.is_empty() {
            format!("exit {}", self.exit_status)
        } else {
            format!("exit {} ({})", self.exit_status, self.signal)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "each capability is independent")]
pub struct PaneCan {
    pub compact: bool,
    pub compact_focus: bool,
    pub clear: bool,
    pub r#type: bool,
}

/// A Lua plugin's decoration. Kind and tone are the pane decoration enums in the wire schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneDecoration {
    pub plugin: String,
    pub key: String,
    pub kind: i32,
    pub text: String,
    pub tone: i32,
    pub progress_percent: Option<u32>,
    /// A terminal hue name or lowercase `#rrggbb` the plugin chose, drawn in place of `tone`.
    pub color: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgramStatuses {
    pub display_id: Option<String>,
    pub records: Vec<ProgramStatus>,
}

pub const COMMAND_STATUS_ID: &str = "@command";

impl ProgramStatuses {
    /// Selects a display record from a terminal's program reports and inferred command.
    pub fn select<T>(
        records: &[T],
        has_agent: bool,
        trust_agent_report: bool,
        fields: impl Fn(&T) -> (&str, &str, u64),
    ) -> Option<&T> {
        if has_agent {
            return trust_agent_report
                .then(|| records.iter().find(|record| fields(record).0.is_empty()))
                .flatten();
        }
        let program = records
            .iter()
            .filter(|record| fields(record).0 != COMMAND_STATUS_ID)
            .max_by_key(|record| match fields(record).1 {
                "blocked" => 5,
                "working" => 4,
                "error" => 3,
                "done" => 2,
                "idle" => 1,
                _ => 0,
            });
        let command = records.iter().find(|record| fields(record).0 == COMMAND_STATUS_ID);
        let active = |record| matches!(fields(record).1, "working" | "blocked");
        match (program, command) {
            (Some(program), _) if active(program) => Some(program),
            (Some(program), Some(command)) if !active(command) => {
                Some(if fields(command).2 > fields(program).2 { command } else { program })
            }
            (program, command) => command.or(program),
        }
    }

    /// Active OSC 7501 display record, if any.
    pub fn displayed(&self) -> Option<&ProgramStatus> {
        let id = self.display_id.as_deref()?;
        self.records.iter().find(|record| record.id == id)
    }

    /// State of the active OSC 7501 display record, if any.
    pub fn displayed_state(&self) -> Option<&str> {
        self.displayed().map(|record| record.state)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatus {
    pub id: String,
    pub state: &'static str,
    pub kind: &'static str,
    pub progress_percent: Option<u32>,
    pub app: String,
    pub title: String,
    pub message: String,
    pub since_ms: u64,
    /// Who reported it: `osc7501`, or for the record `@command`, `osc133` or `process`.
    pub source: &'static str,
}

/// The command that resumes a pane's agent session, as its daemon will run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    /// The program and its arguments, one word each.
    pub command: Vec<String>,
    /// Why the arguments the agent was started with did not all go along, when they did not.
    pub uncarried: Option<String>,
}

/// Input a pane's program has left unread, as it stood when its daemon called it stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadInput {
    pub number: u64,
    pub bytes: u32,
    /// Since when, in milliseconds since the Unix epoch, by the daemon's clock.
    pub since_ms: u64,
    /// The program holding the terminal, as its daemon names it.
    pub program: String,
    pub pid: i32,
}

/// A question of a pane's type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneAsks {
    pub type_name: String,
    pub title: String,
    /// When a window took it, in milliseconds since the Unix epoch, by the daemon's clock.
    pub since_ms: u64,
}

impl PaneAsks {
    /// Why the pane reads blocked, wherever that is told.
    pub fn said(&self) -> String {
        format!("{} asks: {}", self.type_name, self.title)
    }
}

/// Whether a pane's agent reports itself, as its daemon judged it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Adapter {
    /// Nothing to say yet: no agent, one that has not ended a turn, or a daemon too old to say.
    #[default]
    Unsaid,
    /// It has reported since it came into the pane.
    Reporting,
    /// It ended a turn having reported nothing, and its daemon knows of an adapter for its
    /// harness, which `zeno harness install` installs.
    Silent,
    /// It ended a turn having reported nothing, and its daemon knows of no adapter for its
    /// harness, whose agents are read off their screens alone.
    None,
}

impl Adapter {
    /// How `zeno window --json` spells it, empty for nothing to say.
    pub fn as_str(self) -> &'static str {
        match self {
            Adapter::Unsaid => "",
            Adapter::Reporting => "reporting",
            Adapter::Silent => "silent",
            Adapter::None => "none",
        }
    }
}

/// What a pane's daemon holds to type at its agent's next idle, empty prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PendingCompaction {
    #[default]
    Nothing,
    /// A compaction.
    Queued,
    /// The prompt a compaction was asked to be followed by, once the compaction has run.
    FollowUp,
}

impl PendingCompaction {
    /// As `zeno window` and the seam spell it, empty for nothing.
    pub fn as_str(self) -> &'static str {
        match self {
            PendingCompaction::Nothing => "",
            PendingCompaction::Queued => "queued",
            PendingCompaction::FollowUp => "follow_up",
        }
    }
}

impl Pane {
    pub fn has_terminal(&self) -> bool {
        matches!(self.kind, PaneKind::Terminal)
    }

    /// Whether the window draws it with a terminal surface, which a pane of rows is, though no
    /// program runs in it.
    pub fn is_drawn_on_a_grid(&self) -> bool {
        matches!(self.kind, PaneKind::Terminal | PaneKind::Rows)
    }

    pub fn require_grid(&self) -> Result<(), String> {
        if self.is_drawn_on_a_grid() { Ok(()) } else { self.require_terminal() }
    }

    /// Refuses a pane that has no agent state to wait for.
    pub fn require_state(&self) -> Result<(), String> {
        self.require_terminal().map_err(|why| {
            let type_name = self.pane_type.as_ref().map(|held| held.name.as_str());
            let address = self.callsign.as_deref().unwrap_or(self.id.as_str());
            PaneType::no_state(type_name, why, address)
        })
    }

    pub fn require_terminal(&self) -> Result<(), String> {
        let name = || self.called().unwrap_or_else(|| self.id.to_string());
        match self.kind {
            PaneKind::Terminal => Ok(()),
            PaneKind::Rows => Err(format!("pane {} holds rows, and no program runs in it", name())),
            PaneKind::Canvas(_) => Err(crate::canvas::terminal_refusal(&name())),
            PaneKind::Conversation(_) => {
                Err(format!("pane {} is a conversation and has no terminal", name()))
            }
            PaneKind::Unknown => Err(format!("pane {} has an unknown kind", name())),
        }
    }

    /// What messaging calls the pane: its callsign, or for a daemon from before callsigns, its
    /// name.
    pub fn called(&self) -> Option<String> {
        self.callsign.clone().or_else(|| self.name.clone())
    }

    /// What the daemon says the pane's agent is doing ([`AgentState::of_pane`]).
    pub fn state(&self) -> AgentState {
        AgentState::of_pane(self.agent_state, self.agent.is_some(), self.unread_input.is_some())
    }

    /// The state a window paints for this pane before attention lays `done` over it: `crashed`
    /// for a pane whose agent ended abnormally and has not been replaced, `waiting` for an idle
    /// agent that said it is waiting on its own work, and otherwise [`Pane::state`].
    pub fn presented_state(&self) -> AgentState {
        let state = self.state();
        if self.agent.is_none() && self.episodes.crash.is_some() {
            AgentState::Crashed
        } else if state == AgentState::Idle && self.facts.waiting.is_some() {
            AgentState::Waiting
        } else {
            state
        }
    }
}

/// What a program in a pane last said of its own progress (OSC 9;4), until it takes it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub state: ProgressState,
    /// How far along, from 0 to 100, when the program said.
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
    Running,
    /// The work failed, and the program is saying so.
    Error,
    /// Running, with no idea how far along. Some agents say this for as long as they work.
    Indeterminate,
    Paused,
}

impl ProgressState {
    pub fn as_str(self) -> &'static str {
        match self {
            ProgressState::Running => "running",
            ProgressState::Error => "error",
            ProgressState::Indeterminate => "indeterminate",
            ProgressState::Paused => "paused",
        }
    }
}

/// What an agent reports about itself, in its own words (MIP-3, section 2). Never read off its
/// screen, and forgotten when the pane's agent changes or leaves.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentFacts {
    /// How much of its whole context window is in use, from 0 to 100.
    pub context_used: Option<f32>,
    /// Current context size in raw tokens, where the harness's adapter reports one.
    pub context_tokens: Option<u64>,
    /// The size of its model's whole context window in tokens, where the adapter reports one.
    pub context_window_tokens: Option<u64>,
    /// How many sub-agents it has running.
    pub subagents: u32,
    pub model: Option<String>,
    /// The reasoning effort its model runs at, as its harness names it: "high".
    pub effort: Option<String>,
    /// What its session has cost, in US dollars.
    pub cost_usd: Option<f64>,
    /// Anything else it chose to say, by name.
    pub other: BTreeMap<String, String>,
    /// What it ended its turn to wait on, work it started itself: it has not finished.
    pub waiting: Option<String>,
}

/// A tab's tree over this machine's panes, label and zoomed tiles.
#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub id: TabId,
    /// What somebody named it. `None` is a tab nobody named, which a caption numbers.
    pub label: Option<String>,
    /// How many times the label has been set. A tab grouped across machines has a label on
    /// every part, and the highest generation is the current one.
    pub generation: u64,
    pub color: crate::color::TabColor,
    pub root: Option<LayoutNode>,
    pub zoomed: Vec<PaneId>,
    /// No window shows it: its panes are hidden, listed apart and brought back from there. The
    /// daemon's fact, set when the tab is made.
    pub hidden: bool,
    /// The daemon's whole tree for the tab, other machines' panes included (MIP-8, Fencil:
    /// spanning-tab-replicated-tree-with-foreign-leaves). `root` is
    /// this tree with only this machine's panes left in it, which is what a region draws; this
    /// is what a window merges across the machines a tab spans (`crate::spanning`).
    pub copy: CopyLayout,
    /// The ordered zoom set for the whole copy, including tiles on other machines.
    pub copy_zoomed: Vec<PaneId>,
    /// How many times a window has written `copy`, which is how the newest of a tab's copies on
    /// its machines is told apart.
    pub layout_generation: u64,
    pub local_float_revision: u64,
}

impl Tab {
    pub fn local_members(&self) -> Vec<&PaneId> {
        let mut panes = self.root.as_ref().map_or_else(Vec::new, LayoutNode::panes);
        panes.extend(
            self.copy
                .floating
                .iter()
                .filter(|float| float.daemon.is_none())
                .map(|float| &float.pane),
        );
        panes
    }

    pub fn float(&self, pane: &PaneId) -> Option<&crate::floating::FloatingPane<Option<String>>> {
        self.copy.floating.iter().find(|float| float.daemon.is_none() && &float.pane == pane)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopyLayout {
    pub root: Option<CopyNode>,
    pub floating: Vec<crate::floating::FloatingPane<Option<String>>>,
    pub float_edits: BTreeMap<PaneId, u64>,
}

impl CopyLayout {
    pub fn tiled(root: CopyNode) -> Self {
        Self { root: Some(root), ..Self::default() }
    }

    pub fn has_foreign(&self) -> bool {
        self.root.as_ref().is_some_and(CopyNode::has_foreign)
            || self.floating.iter().any(|float| float.daemon.is_some())
    }

    pub fn keeps_foreign(&self, pane: &PaneId) -> bool {
        self.root.as_ref().is_some_and(|root| root.keeps_foreign(pane))
            || self.floating.iter().any(|float| float.daemon.is_some() && &float.pane == pane)
    }
}

/// A daemon's whole tree for a tab: its own panes, and the panes on other machines it keeps in
/// their places without running them.
#[derive(Debug, Clone, PartialEq)]
pub enum CopyNode {
    Own(PaneId),
    /// A pane on another machine, with the name the window that wrote it gives that machine.
    Foreign {
        pane: PaneId,
        daemon: String,
    },
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<CopyNode>,
        second: Box<CopyNode>,
    },
}

impl CopyNode {
    /// A tree of this daemon's panes, as a copy that holds nothing else.
    pub fn of(root: &LayoutNode) -> CopyNode {
        match root {
            LayoutNode::Pane(pane) => CopyNode::Own(pane.clone()),
            LayoutNode::Split { axis, ratio, first, second } => CopyNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(CopyNode::of(first)),
                second: Box::new(CopyNode::of(second)),
            },
        }
    }

    /// This tree with only this machine's panes in it, each split holding another machine's
    /// panes alone giving way to its other side. `None` when every pane is another machine's.
    pub fn own(&self) -> Option<LayoutNode> {
        match self {
            CopyNode::Own(pane) => Some(LayoutNode::Pane(pane.clone())),
            CopyNode::Foreign { .. } => None,
            CopyNode::Split { axis, ratio, first, second } => match (first.own(), second.own()) {
                (Some(first), Some(second)) => Some(LayoutNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            },
        }
    }

    /// Whether this copy keeps `pane` as another machine's.
    pub fn keeps_foreign(&self, pane: &PaneId) -> bool {
        match self {
            CopyNode::Own(_) => false,
            CopyNode::Foreign { pane: kept, .. } => kept == pane,
            CopyNode::Split { first, second, .. } => {
                first.keeps_foreign(pane) || second.keeps_foreign(pane)
            }
        }
    }

    pub fn has_foreign(&self) -> bool {
        match self {
            CopyNode::Own(_) => false,
            CopyNode::Foreign { .. } => true,
            CopyNode::Split { first, second, .. } => first.has_foreign() || second.has_foreign(),
        }
    }
}

/// `p1` for this daemon's pane and `~x@devenv` for another machine's, as the daemon's test
/// harness writes them.
impl std::fmt::Display for CopyNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CopyNode::Own(pane) => write!(f, "{pane}"),
            CopyNode::Foreign { pane, daemon } => write!(f, "~{pane}@{daemon}"),
            CopyNode::Split { axis, ratio, first, second } => {
                let axis = match axis {
                    SplitAxis::Columns => "columns",
                    SplitAxis::Rows => "rows",
                };
                write!(f, "{axis}({first}, {second}@{ratio})")
            }
        }
    }
}

/// Which way a split divides its area.
///
/// Named for the arrangement it produces rather than for where a new pane went: a view has to
/// know how to lay two children out long after the moment of splitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// Children sit side by side. `first` is the left one.
    Columns,
    /// Children sit one above the other. `first` is the upper one.
    Rows,
}

/// One tab's pane tree.
///
/// Ratios rather than cells: the daemon's tree is proportions, and a view lays them out at its
/// own size.
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutNode {
    Pane(PaneId),
    Split {
        axis: SplitAxis,
        /// The first child's share of the area, between 0 and 1.
        ///
        /// Compared exactly for change detection, which is safe because it is never
        /// computed here: it arrives from one backend and is stored unchanged, so two
        /// reads of an unmoved divider are the same bits. A ratio Zeno sends *out* is
        /// computed from a drag and never read back.
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    pub fn turns_to(&self, pane: &PaneId) -> Option<Vec<crate::resize::Turn>> {
        use crate::intent::Branch;
        match self {
            Self::Pane(leaf) => (leaf == pane).then(Vec::new),
            Self::Split { axis, first, second, .. } => {
                let (branch, mut turns) = first
                    .turns_to(pane)
                    .map(|turns| (Branch::First, turns))
                    .or_else(|| second.turns_to(pane).map(|turns| (Branch::Second, turns)))?;
                turns.insert(0, crate::resize::Turn { branch, axis: *axis });
                Some(turns)
            }
        }
    }

    pub fn split_ratio(&self, path: &[crate::intent::Branch]) -> Option<f32> {
        use crate::intent::Branch;
        let Self::Split { first, second, ratio, .. } = self else { return None };
        match path.split_first() {
            Some((Branch::First, rest)) => first.split_ratio(rest),
            Some((Branch::Second, rest)) => second.split_ratio(rest),
            None => Some(*ratio),
        }
    }

    pub fn drawn(&self, draws: &impl Fn(&PaneId) -> bool) -> Option<Self> {
        match self {
            Self::Pane(pane) => draws(pane).then(|| self.clone()),
            Self::Split { axis, ratio, first, second } => {
                match (first.drawn(draws), second.drawn(draws)) {
                    (Some(first), Some(second)) => Some(Self::Split {
                        axis: *axis,
                        ratio: *ratio,
                        first: Box::new(first),
                        second: Box::new(second),
                    }),
                    (only, None) | (None, only) => only,
                }
            }
        }
    }

    pub fn whole_path(
        &self,
        path: &[crate::intent::Branch],
        draws: &impl Fn(&PaneId) -> bool,
    ) -> Option<Vec<crate::intent::Branch>> {
        use crate::intent::Branch;
        let Self::Split { first, second, .. } = self else { return None };
        let drawing = |node: &Self| node.panes().into_iter().any(draws);
        let (branch, child, rest) = match (drawing(first), drawing(second)) {
            (true, true) => match path.split_first() {
                None => return Some(Vec::new()),
                Some((Branch::First, rest)) => (Branch::First, first, rest),
                Some((Branch::Second, rest)) => (Branch::Second, second, rest),
            },
            (true, false) => (Branch::First, first, path),
            (false, true) => (Branch::Second, second, path),
            (false, false) => return None,
        };
        let mut whole = child.whole_path(rest, draws)?;
        whole.insert(0, branch);
        Some(whole)
    }

    /// Every pane in the tree, in reading order.
    ///
    /// Allocates, and is meant to: this is called when structure changes, never per byte
    /// or per keystroke. What it is for is the check nothing else can do - whether the
    /// tree and the mirror's pane list describe the same session.
    pub fn panes(&self) -> Vec<&PaneId> {
        let mut found = Vec::new();
        self.collect_panes(&mut found);
        found
    }

    fn collect_panes<'a>(&'a self, found: &mut Vec<&'a PaneId>) {
        match self {
            LayoutNode::Pane(id) => found.push(id),
            LayoutNode::Split { first, second, .. } => {
                first.collect_panes(found);
                second.collect_panes(found);
            }
        }
    }
}

/// A tree on one line: `columns(p1, rows(p2, p3@0.5)@0.5)`.
///
/// Exists for the run log, where "the layout changed" is useless and the shape it changed
/// to is the whole answer, and reused by the conformance drivers - a reviewer deciding
/// whether an expectation is right can hold this in their head, and cannot hold four
/// screens of nested JSON.
impl std::fmt::Display for LayoutNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LayoutNode::Pane(id) => write!(f, "{id}"),
            LayoutNode::Split { axis, ratio, first, second } => {
                let axis = match axis {
                    SplitAxis::Columns => "columns",
                    SplitAxis::Rows => "rows",
                };
                write!(f, "{axis}({first}, {second}@{ratio})")
            }
        }
    }
}

/// Everything a daemon holds, as of one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The last event this snapshot includes. Events after it follow in order.
    pub seq: u64,
    /// Which run of the daemon this is. A new one means everything was rebuilt from its
    /// saved state, and nothing about the previous run carries over.
    pub instance: u64,
    pub tabs: Vec<Tab>,
    pub panes: Vec<Pane>,
    /// The daemon is still bringing back its saved tabs, which arrive as events. Until it
    /// says it has finished, a daemon holding nothing is not an empty one.
    pub restoring: bool,
    /// This run brought its panes back from what a previous run saved, so every process in them
    /// is new. False for a run that took its panes over running, or had nothing saved.
    pub restored_from_file: bool,
    /// What waits for the human, by group, in each group with anything waiting (MIP-4,
    /// section 10; Fencil: messaging-human-participant-and-home). Empty from a daemon over ssh,
    /// since the human is homed where the app runs.
    pub human: BTreeMap<String, HumanNotice>,
    /// The closed panes a reopen can still bring back, newest first.
    pub closed: Vec<ClosedPane>,
    pub plugin_actions: Vec<PluginAction>,
    pub plugin_link_rules: Option<crate::link_rules::PluginLinkRules>,
    /// What every window of the install holds, from the daemon that keeps that: the
    /// workstation's. Absent from every other daemon.
    pub workspace: Option<crate::composition::workspace::Workspace>,
    /// The home directory on the daemon's machine. None from a daemon that does not say.
    pub home: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginAction {
    pub id: String,
    pub title: String,
    pub pane: PluginPaneUse,
    /// Its handler asks the person at a window.
    pub interactive: bool,
    pub menus: Vec<crate::plugin_action::ActionMenu>,
    pub when: Option<crate::pane_filter::PaneFilter>,
    pub run_on: crate::plugin_action::ActionRunOn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginPaneUse {
    None,
    Optional,
    Required,
}

/// The most closed panes a daemon remembers, which forgets the oldest past it without saying so
/// (`zeno_daemon_proto::CLOSED_PANES_KEPT`, which the daemon's client asserts this matches).
pub const CLOSED_PANES_KEPT: usize = 64;

/// A closed pane its daemon remembers, so that a reopen can bring it back under its id, its
/// callsign and its name.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedPane {
    pub id: PaneId,
    /// The tab it was in as it closed, which may be gone.
    pub tab: TabId,
    pub callsign: String,
    /// The name somebody gave it.
    pub label: Option<String>,
    pub cwd: String,
    /// The agent it ran, by the name detection gave it.
    pub agent: Option<String>,
    /// Reopening it starts its agent's session again.
    pub resumes: bool,
    /// When it closed, and the latest it can be reopened: milliseconds since 1970 on its
    /// daemon's clock.
    pub closed_at_ms: u64,
    pub closing: Option<u64>,
    pub until_ms: u64,
    /// Its daemon closed it with its parent, so a reopen that names no pane passes over it.
    pub closed_with_parent: bool,
    /// The pane that made it.
    pub parent: Option<PaneId>,
    pub conversation: Option<crate::attention::ConversationTarget>,
    pub former_placement: Option<ClosedPlacement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClosedPlacement {
    Tiled(crate::floating::TileLocation),
    Floating { pane: crate::floating::FloatingPane<()>, index: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closing {
    pub number: u64,
    pub at_ms: u64,
}

impl ClosedPane {
    pub fn closing(&self) -> Option<Closing> {
        self.closing.map(|number| Closing { number, at_ms: self.closed_at_ms })
    }
}

/// How much of the backend's truth Zeno currently has.
///
/// State rather than an error path: a stale mirror still renders, labeled
/// (`architecture.md`, degradation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Health {
    /// Live control plane. What the mirror says is what the daemon said.
    Connected,
    /// The control plane went quiet or dropped. The last mirror is still the best
    /// available answer, and it is now a guess about the present.
    Stale,
    /// Nothing is connected, and reconnecting means a fresh snapshot. The default,
    /// because a mirror that has never spoken to a daemon knows nothing, and starting at
    /// `Connected` would render an empty session as a real one.
    #[default]
    Disconnected,
}

impl Health {
    pub fn as_str(self) -> &'static str {
        match self {
            Health::Connected => "connected",
            Health::Stale => "stale",
            Health::Disconnected => "disconnected",
        }
    }
}
