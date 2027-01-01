//! What Zeno asks a backend to change.
//!
//! Zeno never mutates: it requests, and what it holds afterwards is whatever the daemon
//! said rather than what the request hoped for (`docs/architecture.md`, ownership of truth).
//! An answer is one of the two ways a daemon says something - a statement about a change it
//! has just made, arriving on the request channel instead of the event stream - so what comes
//! back here may be applied, and nothing here may be assumed.
//!
//! Named for what a view wants rather than for what a daemon offers, like every other noun
//! Zeno owns: a window asks for a side, because that is the question a person answered when
//! they pressed the key.

use std::collections::BTreeMap;

use crate::canvas::{CanvasDocument, CanvasRead, ScriptErrors};
use crate::file_ref::FileRef;
use crate::floating::Bounds;
use crate::mirror::backend::{PaneId, TabId};
use crate::pane_text::{PaneText, Scope};
use crate::plugin_prompt::{PluginAsks, PluginReply};

/// A direction on screen, as a person means it.
///
/// Zeno's own word rather than the daemon's, on the same terms as `SplitAxis`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    /// The name a chord, a menu item and a CLI all spell it with.
    pub fn parse(name: &str) -> Option<Side> {
        match name {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            "up" => Some(Side::Up),
            "down" => Some(Side::Down),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Up => "up",
            Side::Down => "down",
        }
    }
}

/// Where a pane being moved is going.
///
/// Three rather than one because a person means three different things. "Put this beside that"
/// is what dragging a row onto another row is, and it needs somewhere that already exists to
/// land. "Give this a tab of its own" names nowhere, and used to cost three commands and a login
/// shell started and killed on the way (kan `a_2IXGSgZi7`). "Put this in that tab" names a tab
/// and nothing inside it, which is the one that can span machines.
#[derive(Debug, Clone, PartialEq)]
pub enum MoveDestination {
    /// Beside a pane, in that pane's tab, on one side of it.
    ///
    /// Two callers mean two things by it. Dropping a pane on another pane's edge names the side
    /// outright. Dropping a row on a row in another tab means "behind this one in the list",
    /// which is `Side::Right`: the list reads the tab's panes in that order, so the next place
    /// in it is to the right.
    Beside { tab: TabId, pane: PaneId, side: Side },

    /// Into a tab of its own, which the move makes.
    ///
    /// One request rather than three, and that is the whole of why it exists: making a tab and
    /// then moving into it starts a pane nobody wanted, moves the keyboard into it for as long
    /// as it lives, and leaves a stray tab behind if anything fails in between.
    ///
    /// `name` is what to call the new tab, or nothing to leave it unnamed. The dance this
    /// replaces could not name it at all.
    ///
    /// `hidden` makes a tab no window shows, which is what hiding a pane is: the pane goes on
    /// running in a tab of its own that is listed apart, and showing it again is a move into a
    /// new tab that is not hidden.
    NewTab { tab: TabId, name: Option<String>, hidden: bool },

    /// Into a Zeno tab that exists, wherever in it this pane's machine lands.
    ///
    /// **The one destination that can cross machines**, and the whole of what makes a tab hold a
    /// laptop pane beside a devenv pane (MIP-2, stage four; Fencil: zeno-units-window-tab-pane).
    /// The pane does not move machines -
    /// it is a process and stays where it is - what moves is which Zeno tab it belongs to, and
    /// a tab is a grouping Zeno made rather than anything a daemon holds.
    ///
    /// The adapter does the work in two shapes. A tab that already has a part on this pane's
    /// machine takes the pane into it, beside that part's last pane. A tab that does not gets
    /// one: the pane goes into a new tab there under the same Zeno name, which is what makes
    /// the two machines' parts one tab (MIP-3, section 2).
    ///
    /// Distinct from [`MoveDestination::Beside`] rather than a second meaning for its `tab`,
    /// because the two are different requests: `Beside` orders one pane against another in the
    /// tree of the machine running both. This names no pane and orders nothing.
    Tab { tab: TabId },

    /// Into a tab at the place a tree the window worked out over every machine the tab spans
    /// gives it: beside a pane on another machine, or as a column at the right of the whole tab
    /// (MIP-8, section 6; Fencil: spanning-tab-merge-and-window-writes).
    InTree(InTree),
}

/// A tab's whole tree as a pane being placed leaves it, written to the machine running that pane
/// (MIP-8, section 4; Fencil: spanning-tab-merge-and-window-writes). The tree names the pane as
/// that machine's, so a pane being made is named
/// before it is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct InTree {
    pub tab: TabId,
    pub layout: crate::mirror::backend::CopyLayout,
    /// The tab's layout generation afterwards.
    pub generation: u64,
    /// The generation of the copy the tree was worked out from, 0 when this machine holds no
    /// part of the tab yet.
    pub based_on: u64,
    pub based_on_local_float_revision: u64,
    pub zoomed_panes: Vec<PaneId>,
    /// Whether the tab is hidden, which a part this makes has to say too: every part of a tab
    /// says the same.
    pub hidden: bool,
    pub color: Option<crate::color::TabColor>,
}

/// Which child a step down a tree takes.
///
/// A tree is addressed by the turns taken to reach a node, because the nodes have no names -
/// a divider is not a thing a daemon hands out an id for, it is a position in a shape that
/// changes under it. Turns stay meaningful as the tree around them changes shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Branch {
    First,
    Second,
}

/// The pane a new pane is made as a helper of (MIP-7, Fencil: helper-relation-explicit-on-pane),
/// and what that pane is called: the hidden
/// tab a parent's helpers share is named for it, and a parent on another machine is named by nothing
/// that machine's daemon holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    pub pane: PaneId,
    pub name: String,
}

/// Where a new tab's pane starts, and whether anybody chose it.
///
/// The difference decides what a directory that cannot be entered means. One somebody named is
/// what they wanted, so the tab is refused; one taken from the pane the tab was made beside was
/// only a guess at what they wanted, and the daemon starts the pane at home instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Directory {
    Named(String),
    Inherited(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PanePlacement {
    Beside {
        pane: PaneId,
        side: Side,
        ratio: Option<f32>,
        join_zoom: bool,
    },
    /// The window reserves this new name before asking the daemon.
    NewTab {
        tab: TabId,
        hidden: bool,
    },
    /// Adds a machine's first pane to a tab the window already holds.
    JoinTab {
        tab: TabId,
        hidden: bool,
    },
    Floating {
        tab: TabId,
        anchor: Option<PaneId>,
        bounds: Bounds,
    },
    /// The window names the new pane in the tab's whole tree before asking.
    InTree {
        pane: PaneId,
        at: InTree,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewPane {
    pub show_in_sidebar: Option<bool>,
    pub name: Option<String>,
    pub quiet: bool,
    pub body: NewPaneBody,
}

/// A pane's type by name, and a JSON object of the arguments it is made with. Its daemon checks both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPaneType {
    pub name: String,
    pub args_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewPaneBody {
    Terminal {
        cwd: Option<Directory>,
        run: Option<String>,
        parent: Option<Parent>,
        /// A first prompt for the agent `run` starts, typed once it is idle at an empty prompt.
        prompt: Option<String>,
        /// None is a shell.
        typed: Option<Box<NewPaneType>>,
    },
    Canvas {
        document: CanvasDocument,
        opened_by: Option<PaneId>,
    },
    Conversation(crate::attention::ConversationTarget),
}

impl Default for NewPaneBody {
    fn default() -> Self {
        Self::Terminal { cwd: None, run: None, parent: None, prompt: None, typed: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackendIntent {
    CreatePane {
        placement: PanePlacement,
        new: NewPane,
    },
    WriteCanvas {
        pane: PaneId,
        document: CanvasDocument,
    },
    ClosePane {
        pane: PaneId,
        /// The pane whose agent asked for it, or nothing when a person did.
        by: Option<PaneId>,
        after_turn: bool,
        accepted_helpers: Vec<String>,
    },
    /// Grows or shrinks a pane against its neighbour, by a share of the region.
    ///
    /// Unlike `SetSplitRatio`, which names a divider by the turns down to it and says exactly
    /// where it should sit, this names a pane and a direction. That is what a keystroke means:
    /// somebody holding a chord down wants this pane bigger, and which divider moves to
    /// achieve that is a question about a tree they are not looking at.
    ///
    /// The daemon resolves which divider a direction refers to.
    ResizePane {
        pane: PaneId,
        direction: Side,
        /// How far, as a share of the region between 0 and 1. `None` takes the daemon's own
        /// step, which is what a keybinding wants.
        ///
        /// A fraction rather than a distance, and named for it, because what moves is a
        /// divider's ratio and the daemon has no idea how many points a cell is.
        fraction: Option<f32>,
    },

    /// Makes one pane fill its tab, or puts it back.
    ///
    /// A toggle, because that is what one key does. The adapter reads what is zoomed now from
    /// its mirror and asks the daemon for the other.
    ZoomPane {
        pane: PaneId,
    },
    SetZoom {
        pane: PaneId,
        panes: Vec<PaneId>,
    },

    /// Exchanges two panes' places in their tab's tree.
    ///
    /// What dragging one row past another in the agent list means. An exchange rather than an
    /// insertion because a tree has no "between": moving a pane to an arbitrary position would
    /// mean rebuilding the arrangement around it, and there is no reading of that a person
    /// dragging one row expects.
    ///
    /// Both panes are in the same tab. Crossing tabs is [`BackendIntent::MovePane`].
    SwapPanes {
        pane: PaneId,
        with: PaneId,
    },

    /// Moves a pane out of its place and puts it somewhere else.
    ///
    /// Asked of the daemon running the pane, which keeps running it: a pane is a PTY the daemon
    /// owns, so a move changes where it sits and never which machine it is on. Beside another
    /// machine's pane is a place in a tab's tree like any other ([`MoveDestination::InTree`]).
    MovePane {
        pane: PaneId,
        to: MoveDestination,
    },

    /// Closes a tab, and every pane in it with it.
    ///
    /// The one verb here that destroys more than it names. Zeno sends it rather than closing
    /// the panes one at a time because a daemon closing its own tab is one act, where N closes
    /// is N chances to be interrupted half way and left with a tab holding one pane.
    CloseTab {
        tab: TabId,
    },

    /// Moves one divider in a tab's tree.
    SetSplitRatio {
        tab: TabId,
        /// The turns from the tab's root to the split being moved.
        path: Vec<Branch>,
        /// The first child's share afterwards, between 0 and 1.
        ratio: f32,
    },

    /// Calls a pane what somebody wants to call it.
    ///
    /// The name is the daemon's to keep, which is the whole reason this is an intent rather
    /// than something Zeno remembers: any client can set one, the daemon writes it down, and
    /// it comes back after a daemon restart. Zeno holding its own would be a second answer
    /// that no other client could see and that a restart would strand.
    RenamePane {
        pane: PaneId,
        /// `None` takes the name away, leaving the pane called after its directory again.
        name: Option<String>,
    },

    SetPaneColor {
        pane: PaneId,
        color: Option<String>,
    },

    /// Sets or removes settings a plugin has for one pane alone, which beat the config file's for
    /// as long as the pane lasts. Its daemon keeps them, and checks each against the plugin.
    SetPanePluginSettings {
        pane: PaneId,
        plugin: String,
        /// Each key and its value as JSON.
        set_json: BTreeMap<String, String>,
        unset: Vec<String>,
    },

    /// Compacts the context of the agent in a pane, at its next idle, empty prompt.
    ///
    /// The daemon types it, because the daemon is what can tell when the agent's prompt is empty
    /// and what its harness calls compacting.
    CompactPane {
        pane: PaneId,
        /// What the compaction should keep, where the agent's harness takes one.
        focus: Option<String>,
        /// The prompt typed once the compaction has run, so the agent carries on.
        then: Option<String>,
        guards: CompactionGuards,
    },

    /// Clears the context of the agent in a pane, at its next idle, empty prompt, as a
    /// compaction is typed.
    ClearPane {
        pane: PaneId,
        /// The prompt typed once the clear has run.
        then: Option<String>,
        guards: CompactionGuards,
    },

    /// Marks a pane unread: its idle agent reads as finished and unseen until somebody sees it.
    MarkUnread {
        pane: PaneId,
    },

    /// Marks a pane's finish seen, as a look at it in a window does.
    MarkSeen {
        pane: PaneId,
    },

    /// Brings back a pane its daemon remembers closing, under its id, callsign and name, where it
    /// was ([`crate::mirror::ClosedPane`]).
    ///
    /// The daemon's to do, because it holds what was remembered and decides where the pane goes:
    /// its tab may have changed since it closed.
    ReopenPane {
        /// Its id, or its callsign as it closed.
        pane: String,
        /// A tab to make when it needs one, which the window mints and takes before it asks, as
        /// for [`PanePlacement::NewTab`].
        tab: TabId,
        /// The whole tree a window worked out when the previous tab spans machines.
        at: Option<Box<InTree>>,
    },

    /// Restarts the agent in a pane, in the session it reported: the daemon ends it and types the
    /// session's resume at the shell it leaves, the command a daemon restart would run.
    ///
    /// The daemon's to do, because it holds the terminal whose input has to be emptied first and
    /// knows how the agent resumes.
    RestartAgent {
        pane: PaneId,
        /// Set for the resumed agent alone.
        env: BTreeMap<String, String>,
        /// When true, refuse without ending the agent if its prompt holds unsent text.
        refuse_with_draft: bool,
    },

    /// Starts what a pane's type runs again, with what it saved unless it is to start over.
    RestartType {
        pane: PaneId,
        start_over: bool,
    },

    /// Makes a pane quiet, or lets it ask for the person again.
    ///
    /// `None` is the other of what it is now, read from the mirror as zoom is, which is what a
    /// menu item means; `Some` is what a script means, which must not depend on what the pane
    /// was before.
    QuietPane {
        pane: PaneId,
        quiet: Option<bool>,
    },

    /// Calls a tab what somebody wants to call it.
    ///
    /// Separate from [`BackendIntent::RenamePane`] rather than one verb over a target, because
    /// a tab's name is held on every machine the tab spans and is ordered by a generation.
    RenameTab {
        tab: TabId,
        /// `None` takes the name away, leaving the tab numbered again.
        name: Option<String>,
        /// Higher than any this tab's name has had on any machine, so that every part adopts
        /// it and a part that missed it is renamed when its daemon reconnects (MIP-3, section
        /// 2). The daemon refuses a lower one.
        generation: u64,
    },

    SetTabColor {
        tab: TabId,
        color: crate::color::TabColor,
    },

    /// Writes a tab's whole tree on one machine holding part of it, other machines' panes
    /// included: how a window catches a machine's copy up with the tab it merged from every
    /// copy (MIP-8, `crate::spanning`; Fencil: spanning-tab-merge-and-window-writes). The daemon
    /// refuses one worked out from an older copy
    /// than it holds, or one that would lose or invent a pane of its own.
    SetTabTree {
        tab: TabId,
        layout: crate::mirror::backend::CopyLayout,
        zoomed: Vec<PaneId>,
        /// The tab's layout generation afterwards.
        generation: u64,
        /// The generation of the copy the tree was worked out from.
        based_on: u64,
        based_on_local_float_revision: u64,
    },

    SetFloating {
        pane: PaneId,
        tab: TabId,
        change: crate::floating::Change,
    },

    /// Has a pane float over a window of the workstation whose daemon has that identity, out
    /// of whatever tab holds it. `rev` is the workstation's count for the place it keeps.
    FloatOverWindow {
        pane: PaneId,
        workstation: String,
        window: String,
        rev: u64,
    },

    /// Has a pane stop floating over a window: back where it was before it floated when
    /// `show`, and hidden otherwise. Refused when the pane's own count is above `rev`.
    LeaveWindowFloat {
        pane: PaneId,
        rev: u64,
        show: bool,
    },

    /// Hides a tab from every window, or brings it back, its panes arranged as they were: how a
    /// parent's helpers come forward together and go back (MIP-7, section 5; Fencil:
    /// helpers-shared-hidden-tab).
    SetTabHidden {
        tab: TabId,
        hidden: bool,
        /// A name the tab takes in the same change, at [`crate::making::HELPERS_TAB_GENERATION`]:
        /// a helpers' tab coming forward called after its parent as it is now.
        name: Option<String>,
    },

    /// Tells a daemon that a parent its helpers there name has closed on another machine, which
    /// only a window sees: they stop being quiet, and the person is told (MIP-7, section 6; Fencil:
    /// helpers-close-with-maker).
    ParentClosed {
        parent: PaneId,
        /// What the parent was called as it closed, for the person's notice.
        called: Option<String>,
        closing: Option<crate::mirror::backend::Closing>,
    },

    /// Makes a helper the helper of another pane, as `zeno pane adopt` asks (MIP-7, Fencil:
    /// helper-parent-changes).
    ///
    /// The daemon holding the helper's to do, because it holds the helper's record and its tab,
    /// which it moves among the new parent's helpers when the helper was in its old parent's.
    AdoptHelper {
        helper: PaneId,
        parent: Parent,
        /// A tab to make for the parent's helpers when that daemon holds none, minted by the
        /// window as for [`PanePlacement::NewTab`]. Made hidden, so no window takes it.
        tab: TabId,
    },
}

impl BackendIntent {
    /// This intent as a log line: everything about it except anything somebody typed.
    ///
    /// A name is text a person wrote about their own work - "🔥 payments spike" says what they
    /// are doing and possibly who for - and the run log is a file destined for a bug report.
    /// The same rule keystrokes already follow: what was pressed is recorded by shape rather
    /// than by content, and what a name says is recorded as whether there was one
    /// (`architecture.md`, the diagnostic log).
    ///
    /// Everything else is its ordinary debug form, because a split's side and a resize's step
    /// are facts about Zeno rather than about the person using it.
    pub fn redacted(&self) -> String {
        match self {
            BackendIntent::RenamePane { pane, name } => {
                format!("RenamePane {{ pane: {pane}, name: {} }}", named(name.as_deref()))
            }
            BackendIntent::RenameTab { tab, name, generation } => format!(
                "RenameTab {{ tab: {tab}, name: {}, generation: {generation} }}",
                named(name.as_deref())
            ),
            BackendIntent::SetTabHidden { tab, hidden, name } => format!(
                "SetTabHidden {{ tab: {tab}, hidden: {hidden}, name: {} }}",
                named(name.as_deref())
            ),
            BackendIntent::ParentClosed { parent, called, .. } => {
                format!("ParentClosed {{ parent: {parent}, called: {} }}", named(called.as_deref()))
            }
            // A command line, for the reason above and one more: an environment set on the way
            // to a program is a normal thing to type, and a token is a normal thing to set.
            BackendIntent::CreatePane { placement, new } => {
                let at = match placement {
                    PanePlacement::Beside { pane, side, ratio, .. } => {
                        format!("pane: {pane}, side: {side:?}, ratio: {ratio:?}")
                    }
                    PanePlacement::NewTab { tab, hidden }
                    | PanePlacement::JoinTab { tab, hidden } => {
                        format!("tab: {tab}, hidden: {hidden}")
                    }
                    PanePlacement::Floating { tab, anchor, .. } => {
                        format!("floating over tab {tab}, anchor: {anchor:?}")
                    }
                    PanePlacement::InTree { pane, at } => format!(
                        "pane: {pane}, tab: {}, generation: {}, based_on: {}, hidden: {}",
                        at.tab, at.generation, at.based_on, at.hidden,
                    ),
                };
                let body = match &new.body {
                    NewPaneBody::Terminal { cwd, run, parent, prompt, typed } => format!(
                        "cwd: {cwd:?}, run: {}, parent: {}, prompt: {}, type: {:?}",
                        counted(run.as_ref()),
                        made_by(parent.as_ref()),
                        counted(prompt.as_ref()),
                        typed.as_ref().map(|typed| &typed.name),
                    ),
                    NewPaneBody::Canvas { document, opened_by } => {
                        format!("document: {document:?}, opened_by: {opened_by:?}")
                    }
                    NewPaneBody::Conversation(_) => "conversation".into(),
                };
                format!(
                    "CreatePane {{ {at}, name: {}, quiet: {}, {body} }}",
                    named(new.name.as_deref()),
                    new.quiet,
                )
            }
            BackendIntent::SetPanePluginSettings { pane, plugin, set_json, unset } => format!(
                "SetPanePluginSettings {{ pane: {pane}, plugin: {plugin}, set_json: {set_json:?}, \
                 unset: {unset:?} }}"
            ),
            BackendIntent::CompactPane { pane, focus, then, guards } => format!(
                "CompactPane {{ pane: {pane}, focus: {}, then: {}, guards: {guards:?} }}",
                counted(focus.as_ref()),
                counted(then.as_ref())
            ),
            BackendIntent::ClearPane { pane, then, guards } => format!(
                "ClearPane {{ pane: {pane}, then: {}, guards: {guards:?} }}",
                counted(then.as_ref())
            ),
            // A variable's value can be a proxy's password.
            BackendIntent::RestartAgent { pane, env, refuse_with_draft } => format!(
                "RestartAgent {{ pane: {pane}, env: {:?}, refuse_with_draft: {refuse_with_draft} }}",
                env.keys().collect::<Vec<_>>()
            ),
            other => format!("{other:?}"),
        }
    }
}

/// How much text there was, without saying what it said.
fn counted(text: Option<&String>) -> String {
    match text {
        Some(text) => format!("<{} character(s)>", text.chars().count()),
        None => "<none>".to_string(),
    }
}

/// Whether a rename asked for a name or asked for none, without saying what it was.
fn named(name: Option<&str>) -> &'static str {
    match name {
        Some(_) => "<given>",
        None => "<cleared>",
    }
}

/// Whose helper a new pane is, by the parent's id alone: its name is something somebody typed.
fn made_by(parent: Option<&Parent>) -> String {
    parent.map_or_else(|| "<none>".to_string(), |parent| parent.pane.to_string())
}

/// What a daemon said about a change it just made.
///
/// Only what no event can say: *which* of the things that appeared is the one this request
/// made, which Zeno uses to point its keyboard. Everything the change did arrived as events
/// before the answer, so by the time a submit returns the mirror already shows it.
/// What a pane must still be for a compaction or a clear to go ahead. The default asks nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionGuards {
    pub session: Option<ExpectedSession>,
    pub context: Option<u64>,
    pub unless_pending: bool,
    pub operation: Option<String>,
    /// Takes back the work queued under `operation` instead of queuing any.
    pub cancel: bool,
}

/// The session a guarded compaction expects its pane's agent to be in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedSession {
    NoSession,
    Is(String),
}

impl CompactionGuards {
    /// Whether it asks anything, which only a daemon that knows guards can answer.
    #[must_use]
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// The pane a request made, when it made one.
    pub created: Option<PaneId>,
    /// The callsign its daemon drew that pane, when it said.
    pub callsign: Option<String>,
    /// The tab a request made, when it made one.
    ///
    /// Needed for the same reason and by a different part of the window: a new tab is
    /// somewhere no region is looking, and Zeno decides what a region shows itself
    /// (`architecture.md`, cursors are written, not read).
    pub created_tab: Option<TabId>,
    /// What a restart did, which nothing on screen says once the agent is back.
    pub restarted: Option<Restarted>,
    /// What a reopen brought back beyond the pane it made.
    pub reopened: Option<Reopened>,
    pub canvas_revision: Option<u64>,
    /// The daemon found nothing to change: a cancel that found nothing queued under its
    /// operation, which the person is told ([`NOTHING_TO_CANCEL`]).
    pub unchanged: bool,
    /// With `unchanged`: the cancel's operation had typed its work already
    /// ([`CANCEL_TOO_LATE`]).
    pub already_typed: bool,
}

/// What a compaction's or a clear's cancel says when nothing was queued under its operation.
pub const NOTHING_TO_CANCEL: &str = "(nothing was queued under that operation)";

pub fn nothing_to_cancel(operation: Option<&str>) -> &'static str {
    match operation {
        Some(name) if !name.is_empty() => NOTHING_TO_CANCEL,
        _ => "(no matching unnamed work was queued)",
    }
}

/// What the cancel says when the operation's work was typed before the cancel came.
pub const CANCEL_TOO_LATE: &str =
    "(that operation's work was already typed, so nothing was taken back)";

/// What a daemon did to reopen a pane, beyond making it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reopened {
    /// The tab it went into.
    pub tab: TabId,
    /// Its agent's session was started again.
    pub resumed: bool,
    /// Its callsign and its name as it closed, when an open pane held either and it came back
    /// without it.
    pub callsign_taken: Option<String>,
    pub name_taken: Option<String>,
}

/// What a daemon did to restart a pane's agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restarted {
    /// The program it ended.
    pub program: String,
    /// It was killed, having not ended when asked to.
    pub killed: bool,
    /// The line typed at the pane's shell to resume the session.
    pub typed: String,
    /// True when `refuse_with_draft` stopped the restart before ending the agent.
    pub prompt_has_draft: bool,
}

/// Why a backend did not come back saying a change was made.
///
/// Mostly prose to hand back to whoever asked, because there is usually no second thing to
/// try: a refused split is a split that did not happen, and the honest response is to say so
/// rather than to answer as though it had. A few replies carry facts the window can act on.
///
/// A request whose state already holds is a success, not one of these (`architecture.md`,
/// degradation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The window's picture of what the request named is stale.
    ///
    /// Not a failure of the request so much as a report about Zeno: the window is showing
    /// something that is not there, and every later request about it will be refused the same
    /// way. The answer is to ask the daemon what it does hold.
    NotThere(String),

    /// The backend was asked and never said what came of it.
    ///
    /// Not a refusal at all, and the one answer here that must not be reported as one: the
    /// request may have reached the daemon, so the change may well have happened and only the
    /// answer was lost - a caller told it was refused sends the request again (kan
    /// a_2LOHfLmsL). Whatever did happen arrives on the daemon's own events.
    ///
    /// `made` is the pane a request that makes one would have made, under the name it was sent
    /// with, so whoever asked can find it or close it rather than ask for a second.
    Unanswered { detail: String, made: Option<PaneId> },

    /// A fresh list of active helpers for the window to confirm before retrying.
    CloseBlocked { detail: String, helpers: Vec<ActiveHelper> },

    /// Anything else. The request did not happen, and saying so is all there is to do.
    Declined(String),
}

impl Refusal {
    /// What the backend said, for a log or a message back to whoever asked.
    pub fn detail(&self) -> &str {
        match self {
            Refusal::NotThere(detail)
            | Refusal::Unanswered { detail, .. }
            | Refusal::CloseBlocked { detail, .. }
            | Refusal::Declined(detail) => detail,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.detail())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHelper {
    pub pane: PaneId,
    pub name: String,
}

/// How big a pane's terminal is, in cells: the size its program last saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug)]
pub struct PluginActionOutcome {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
    /// What the handler returned as data, as JSON text.
    pub json: Option<String>,
}

/// Lua a program gave to run once on a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaScript {
    pub source: String,
    /// What an error calls the code.
    pub chunk_name: String,
    /// The pane the script calls its own, by id or callsign.
    pub pane: Option<String>,
    /// Zero leaves the time to the backend.
    pub timeout_ms: u64,
    pub json: bool,
}

/// What a [`LuaScript`] printed and returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaRan {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
    /// What it returned, as JSON.
    pub json: Option<String>,
}

/// Lua a program gave to load on a backend as an ephemeral plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaWatch {
    pub name: String,
    pub source: String,
    /// The pane whose closing for good ends it.
    pub owner_pane: Option<String>,
    pub ttl_ms: Option<u64>,
}

/// An ephemeral plugin a backend loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaWatched {
    pub name: String,
    pub owner_pane: String,
    pub expires_at_ms: Option<u64>,
}

/// Where a canvas's post was kept: the group, and the post's number in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasPosted {
    pub group: String,
    pub seq: u64,
}

/// Who runs a plugin's action. Its handler may ask the person only when they ran it themselves,
/// or when a canvas they are looking at did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionCaller {
    OmniBar,
    Key,
    Program,
    /// A canvas's page, through `window.zeno`.
    Canvas,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginLinkClick {
    pub pane: PaneId,
    pub daemon: crate::composition::DaemonId,
    pub text: Vec<u8>,
    pub captures: Vec<Option<Vec<u8>>>,
}

/// How a run of a plugin's action stands: finished, or waiting on the person.
#[derive(Debug)]
pub enum PluginActionStep {
    Done(PluginActionOutcome),
    Asks(PluginPrompt),
}

/// What an action's handler asks the person, with `ui.pick`, `ui.input` or `ui.confirm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPrompt {
    /// Names it to [`BackendChannel::answer_plugin_prompt`], on the backend that asked.
    pub id: u64,
    pub plugin: String,
    pub title: String,
    pub asks: PluginAsks,
}

/// How a question ended for the person it was shown to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginAnswer {
    Given(PluginReply),
    Dismissed,
    /// The window that showed it closed, so there is nowhere to show another.
    WindowClosed,
}

/// What a search of a pane's list found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFound {
    /// The id of the list, or None when the pane shows none.
    pub list: Option<String>,
    pub matching: u64,
    /// Which match the list went to, from 0.
    pub at: Option<u64>,
}

/// A way to ask one backend for a change.
///
/// One per daemon rather than one per pane, unlike the input channels: these are about
/// structure, and structure belongs to the daemon rather than to any pane in it.
pub trait BackendChannel: Send + Sync + std::fmt::Debug {
    /// Asks, and says why not.
    fn submit(&self, intent: &BackendIntent) -> Result<Outcome, Refusal>;

    fn ensure_quick_terminal(&self) -> Result<PaneId, Refusal> {
        Err(Refusal::Declined("this backend does not hold a quick terminal".to_string()))
    }

    /// Runs a plugin action on `pane`, for a person whose focused pane is `caller_pane`.
    fn run_plugin_action(
        &self,
        _run: crate::plugin_action::ActionRun<'_>,
        _pane: Option<&PaneId>,
        _caller_pane: Option<&PaneId>,
        _tab: Option<&crate::plugin_action::ActionTab>,
    ) -> Result<PluginActionStep, Refusal> {
        Err(Refusal::Declined("this backend does not run plugin actions".to_string()))
    }

    fn run_workstation_action(
        &self,
        _run: crate::plugin_action::ActionRun<'_>,
        _window: &crate::plugin_action::ActionWindow,
    ) -> Result<PluginActionStep, Refusal> {
        Err(Refusal::Declined("this backend does not run workstation actions".to_string()))
    }

    fn run_plugin_link(
        &self,
        _action: &str,
        _click: PluginLinkClick,
    ) -> Result<PluginActionStep, Refusal> {
        Err(Refusal::Declined("this backend does not run plugin actions".to_string()))
    }

    /// Loads the preview card of `plugin`'s link rule `rule` for one match, waiting as long as
    /// the plugin may take. None when the plugin had nothing to show. Refused once the daemon
    /// runs other plugin code or settings than `generation`, which the rule was published with.
    fn load_link_preview(
        &self,
        _generation: &str,
        _plugin: &str,
        _rule: &str,
        _matched: PluginLinkClick,
    ) -> Result<Option<crate::overlay::Card>, Refusal> {
        Err(Refusal::Declined("this backend does not load link previews".to_string()))
    }

    /// Answers what a plugin's action asked, and runs the action on from there.
    fn answer_plugin_prompt(
        &self,
        _id: u64,
        _answer: PluginAnswer,
    ) -> Result<PluginActionStep, Refusal> {
        Err(Refusal::Declined("this backend does not run plugin actions".to_string()))
    }

    /// Runs Lua once, waiting for as long as the script may take.
    fn run_lua(&self, _script: &LuaScript) -> Result<LuaRan, Refusal> {
        Err(Refusal::Declined("this backend does not run Lua it is given".to_string()))
    }

    /// Loads Lua as an ephemeral plugin.
    fn watch_lua(&self, _watch: &LuaWatch) -> Result<LuaWatched, Refusal> {
        Err(Refusal::Declined("this backend does not run Lua it is given".to_string()))
    }

    /// Reads a pane's history back, and changes nothing: its last `rows` rows, or as far back as
    /// the daemon holds for zero.
    ///
    /// A backend may hand back more than was asked for, as a daemon that cannot read from the
    /// end does, so how much of it a caller wanted is still [`PaneText::tail`], after. A pane's
    /// output never enters the core, so this is the only way anything above the seam sees what a
    /// pane has printed.
    ///
    /// A read rather than an intent because nothing changes: `BackendIntent` is what Zeno
    /// asks a daemon to *do*, and putting a question in it would make `Outcome` - a statement
    /// about a change just made - carry answers to things that changed nothing.
    fn read(&self, pane: &PaneId, scope: Scope) -> Result<PaneText, Refusal>;

    fn find(&self, pane: &PaneId, text: &str) -> Result<crate::pane_text::PaneMatches, Refusal>;

    fn read_canvas(&self, pane: &PaneId) -> Result<CanvasRead, Refusal>;
    fn emit_canvas(
        &self,
        _pane: &PaneId,
        _name: String,
        _data_json: String,
    ) -> Result<(), Refusal> {
        Err(Refusal::Declined("the backend cannot send canvas events".into()))
    }

    /// Posts `body` as the canvas `pane`, to the pane that opened it or to `group`, a group
    /// that pane is in. `delivery` is `now` or `when_idle`, and the group's own when unset.
    fn post_from_canvas(
        &self,
        _pane: &PaneId,
        _body: &str,
        _group: Option<&str>,
        _delivery: Option<&str>,
    ) -> Result<CanvasPosted, Refusal> {
        Err(Refusal::Declined("this backend does not post for a canvas".to_string()))
    }

    /// Tells the daemon what went wrong in the scripts of the page drawn for `revision` of the
    /// HTML canvas `pane`, in place of whatever it was told before. `None` says the page's
    /// scripts did not run, so nothing is known of them.
    fn report_canvas_script_errors(
        &self,
        _pane: &PaneId,
        _revision: u64,
        _errors: Option<ScriptErrors>,
    ) -> Result<(), Refusal> {
        Err(Refusal::Declined("this backend keeps no canvas script errors".to_string()))
    }

    /// A pane's screen as its agent detection reads it, as the daemon encoded it
    /// (`zeno.daemon.PaneCapture`), with the manifest the daemon has in use for `base` when one
    /// is named. Relayed and never read here: like a pane's output, what it holds never enters
    /// the core, and whoever asked for it decodes it.
    fn capture(&self, pane: &PaneId, base: Option<&str>) -> Result<Vec<u8>, Refusal>;

    fn listen_ports(&self, pane: &PaneId) -> Result<Vec<std::net::SocketAddr>, Refusal>;

    /// Looks for `text` in the items of the list in a pane of rows, for as long as that takes.
    /// With `forward` the list goes to the match after `from`, or to the one before it.
    fn find_in_list(
        &self,
        _pane: &PaneId,
        _text: &str,
        _forward: Option<bool>,
        _from: Option<u64>,
    ) -> Result<ListFound, Refusal> {
        Err(Refusal::Declined("this backend shows no lists".to_string()))
    }

    /// Which file a row of a pane of rows stands for, counted from 0.
    fn file_at(&self, _pane: &PaneId, _row: u16) -> Result<Option<FileRef>, Refusal> {
        Ok(None)
    }

    /// Hands files that were dropped on a pane to its type. `cell` is the row and the column under
    /// the pointer, counted from 0, in a pane of rows.
    fn drop_files(
        &self,
        _pane: &PaneId,
        _files: Vec<FileRef>,
        _cell: Option<(u16, u16)>,
    ) -> Result<(), Refusal> {
        Err(Refusal::Declined("this backend hands no files to a pane".to_string()))
    }

    /// How big every pane's terminal is, by pane. A read, for the reason [`Self::read`] is.
    ///
    /// Only the daemon can answer for a pane nobody is drawing: it holds each terminal at the
    /// size the last bridge to draw it asked for, or the size it was made at.
    fn grids(&self) -> Result<BTreeMap<PaneId, Grid>, Refusal>;

    /// What the prompt of a pane's agent holds, read as its daemon reads it before typing there:
    /// nothing for a prompt that is empty or cannot be read, and from a backend that cannot read
    /// one. A read, for the reason [`Self::read`] is.
    fn prompt(&self, _pane: &PaneId) -> Result<Option<String>, Refusal> {
        Ok(None)
    }

    /// Types into a pane - the text, then each key, then Return - and says whether it was queued
    /// for the pane's program: refused, with why, when nothing was typed, and unanswered when
    /// the backend took it and the answer was lost. A backend that cannot answer a send says so.
    fn send(
        &self,
        _pane: &PaneId,
        _text: String,
        _keys: Vec<String>,
        _enter: bool,
        _check_canonical: bool,
    ) -> Result<(), Refusal> {
        Err(Refusal::Declined(format!("{} cannot answer a send", self.description())))
    }

    /// Holds `text` until the pane's agent is idle at an empty prompt, then types it there and
    /// presses Return; says whether the backend is holding it.
    fn send_when_idle(&self, _pane: &PaneId, _text: String) -> Result<(), Refusal> {
        Err(Refusal::Declined(format!(
            "{} cannot hold a send until an agent is idle",
            self.description()
        )))
    }

    /// Hears the callsigns every other machine this window follows holds, for the panes it asks
    /// for after to be drawn none of them. A backend with no callsigns has nothing to do.
    fn callsigns_elsewhere(&self, _held: Vec<String>) {}

    /// Whether the backend runs Lua plugins, compaction among them; `None` while that is not
    /// known, as before it has connected.
    fn runs_plugins(&self) -> Option<bool> {
        None
    }

    /// What this channel is talking to, for the log.
    fn description(&self) -> &str;
}
