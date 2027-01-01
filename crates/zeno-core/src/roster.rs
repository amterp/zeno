//! Every pane every attached daemon holds, whether or not a window is showing it.
//!
//! The view answers "what is on screen". This answers "what exists", which is the other
//! half of the founding desideratum: states are glanceable only if the things carrying them
//! are all in one place, and a pane no region shows is exactly the one most likely to have
//! finished without anybody noticing.
//!
//! Structure only, like the view and for the same reason. What an agent is doing travels on
//! its own per-pane message, because a roster is mostly stable and a state blinks - joining
//! them would republish the whole list every time an agent moved. The shell holds both and
//! puts them together, which it already does to paint a pane's border.
//!
//! Ordered and labelled here rather than in the shell. Both are decisions: which pane a
//! person sees first, and what a pane is called when its id means nothing to anybody. A
//! shell that sorted for itself would be a second place those decisions live, and the CLI
//! and the agent-facing API would each need their own copy (`architecture.md`, one action
//! path).
//!
//! **Tab, then pane.** A flat list of panes cannot say which of them sit side by side in one
//! tab, which is the question "where has that agent got to" actually asks - and a window shows
//! one tab at a time, so the tab is the thing a person navigates between. The nesting is here
//! rather than rebuilt by each reader for the same reason the order is: it is a decision, and
//! the sidebar, the CLI and an agent must not each make their own.
//!
//! **The machine is not a level of it.** A tab may hold panes on two machines (MIP-2, Fencil:
//! sidebar-machine-footer, zeno-units-window-tab-pane), so
//! grouping by machine would be a list that no longer describes the window beside it. Which
//! machine holds a pane is on the pane, and a machine holding no panes at all is in `machines`
//! below - a state that would otherwise have nowhere to be said.

use std::collections::{BTreeMap, BTreeSet};

use crate::composition::{Composition, DaemonId, PaneKey, ZenoTab};
use crate::config::Rgb;
use crate::mirror::Mirror;
use crate::mirror::backend::{CopyNode, Health, Pane, PaneId, PaneKind, TabId};
use crate::spanning;

/// Everything the attached daemons hold, in the order to show it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Roster {
    pub quick_terminal: Option<RosterPane>,
    /// The panes floating over the window whichever tab it shows, from the back of their
    /// stack. Apart from `tabs` because no tab of the window holds one, and from `hidden`
    /// because each is on screen unless it is minimized.
    pub window_floating: Vec<RosterPane>,
    /// The window's tabs, in the order it walks them.
    pub tabs: Vec<RosterTab>,

    /// The machines behind them, for the states no pane can carry.
    ///
    /// A machine that is connected and holding panes says nothing here that its panes do not
    /// already say; what needs somewhere to go is a machine that is unreachable, and a machine
    /// holding nothing at all. Without a per-machine heading over the tabs, the second would
    /// vanish from the window entirely, and a machine you asked to see and cannot use is the
    /// bug `a_2HpkpfIfq` was about.
    pub machines: Vec<RosterMachine>,

    /// The tabs no window shows, which are what hiding a pane makes: each pane hidden on its
    /// own tab, and any pane made beside one in it.
    ///
    /// Apart from `tabs` because nothing about them is the window's: no chord reaches them, no
    /// place numbers them, and nothing draws them, so every `place` here is 0 and every
    /// `on_screen` false. Listed so that what their agents are doing is still in view and each
    /// can be brought back. Every window lists the same ones, because hiding is a daemon's fact.
    pub hidden: Vec<RosterTab>,
}

/// One attached machine, as something to say a word about and somewhere to put a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterMachine {
    pub id: DaemonId,

    /// `connected`, `stale` or `disconnected`, as the mirror answers it.
    pub health: Health,

    /// How many panes it holds, on screen or not. Zero is the state worth drawing.
    pub panes: usize,

    /// What its last restart cost, in a few words, while that restart still needs somebody
    /// ([`crate::mirror::Restart::outstanding`]). The other state worth a row of its own.
    pub restarted: Option<String>,

    /// Its home directory, which its panes' paths show as `~`. None until its daemon has said.
    pub home: Option<String>,
}

/// The color that marks a machine's rows in the agent list.
///
/// What the config file chose for it when it chose one, and otherwise a color drawn from its
/// name: the same machine gets the same color in every window and every launch, because the
/// only input is the name. Drawn from a name rather than handed out in config order, so a
/// machine keeps its color when another is added or removed (amterp, kan a_2Mi2uZQUx).
///
/// Two names can land on one color, and there are six to go round. That is what the config
/// file's `color` is for.
pub fn machine_color(id: &DaemonId, chosen: &BTreeMap<DaemonId, Rgb>) -> Rgb {
    if let Some(chosen) = chosen.get(id) {
        return *chosen;
    }
    let hash = fnv1a(id.to_string().as_bytes());
    MACHINE_COLORS[usize::try_from(hash).unwrap_or_default() % MACHINE_COLORS.len()]
}

/// What a machine's mark may be painted in when the file says nothing.
///
/// Chosen to stay clear of the colors Zeno ships for agent states - cyan, orange, indigo,
/// green and grey - because the mark sits on the same row as a state's dot, and a machine
/// that looked like `working` would be a row that lies. Six rather than more: past six, hues
/// stop being told apart at the size of a swatch.
const MACHINE_COLORS: [Rgb; 6] = [
    Rgb { red: 0xff, green: 0x4f, blue: 0x9a },
    Rgb { red: 0xf2, green: 0xc2, blue: 0x00 },
    Rgb { red: 0xa8, green: 0x78, blue: 0x4f },
    Rgb { red: 0xb2, green: 0x5c, blue: 0xe6 },
    Rgb { red: 0xe5, green: 0x48, blue: 0x4d },
    Rgb { red: 0x8d, green: 0x94, blue: 0x40 },
];

/// FNV-1a over 32 bits. Written out rather than taken from `std`, because `std`'s hasher is
/// free to change between Rust releases and a machine's color must not.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, &byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// One tab, as something to list and something to go to.
#[derive(Debug, Clone, PartialEq)]
pub struct RosterTab {
    pub color: Option<String>,
    pub id: TabId,
    pub folded: bool,
    pub zoomed_pane_ids: Vec<PaneId>,
    pub tab_tile_count: usize,

    /// The machines holding panes in it, in the order their regions sit on screen.
    ///
    /// One for every tab until somebody groups two. What a reader wants it for is the tab
    /// itself saying nothing about machines: a tab may span them, so the machine goes on the
    /// pane row, and this is how anything that needs the set gets it without walking the panes.
    pub daemons: Vec<DaemonId>,

    /// Where this tab's caption sits in the agent list, counting from one.
    ///
    /// What a tab nobody has named is called, and the press ⌘1 to ⌘9
    /// name it by once the window holds more than one tab. Whether a chord names it at this
    /// moment is [`Numbering::on_tab`], not this. Counted
    /// across every daemon rather than within one. Zero when hidden or listed under a parent.
    pub place: usize,

    /// What to call this tab to somebody who did not open it.
    pub label: String,

    /// Whether this is the tab the window is showing.
    ///
    /// Exactly one tab carries it, because a window shows one at a time. Not the same question
    /// as any of its panes being on screen: a zoomed tab is on screen while all but one of its
    /// panes are not, and that is the honest reading of both - the tab is what the window shows,
    /// and a pane is what the tree inside it renders.
    pub on_screen: bool,

    /// The name somebody gave this tab, if anybody has, on the same terms as a pane's.
    ///
    /// Not derivable from `label` above, which is `Tab <place>` when nobody has named the tab,
    /// so a tab somebody named `Tab 3` reads the same as one nobody named. Renaming has to
    /// start from what was typed.
    pub given_name: Option<String>,

    pub panes: Vec<RosterPane>,
}

impl RosterTab {
    /// Whether reaching this tab leaves a press outstanding.
    ///
    /// A tab holding one pane does not: the press has already landed on the only pane there is,
    /// so naming it would spend the press after it on a chord that can only miss. Here rather
    /// than spelled inline where it is needed, because two readers now depend on it and they
    /// have to agree - [`Landing::named`] decides what a press leaves behind, and
    /// [`Numbering::chord_on_pane`] decides what the sidebar draws beside the pane. A tab that
    /// armed by one rule and drew by the other would show a chord that does not reach it.
    pub fn arms(&self) -> bool {
        self.panes.iter().filter(|pane| pane.shown_in_sidebar()).take(2).count() > 1
    }
}

/// One pane, as something to list rather than something to render.
#[derive(Debug, Clone, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts about a pane, one each")]
pub struct RosterPane {
    pub show_in_sidebar: Option<bool>,
    pub color: Option<String>,
    pub key: PaneKey,
    pub kind: PaneKind<crate::canvas::CanvasInfo>,
    pub pane_type: Option<crate::pane_type::PaneType>,
    pub floating: Option<crate::floating::Placement>,

    /// Where this pane sits among the window's top-level pane rows, counting from one.
    ///
    /// What `zeno window` prints beside the pane and `zeno focus --place` takes back, and
    /// what ⌘1 to ⌘9 name in a window of one tab. Counted across every daemon and every tab rather than
    /// within one, because the sidebar is one list and somebody reading it counts down the
    /// whole thing.
    ///
    /// Positional: it is read off the row rather than remembered, and it moves when a pane
    /// opens or closes above it. That is the cost of numbering the thing that churns, and it
    /// is the right trade once the order is yours to arrange - a number that stayed put when
    /// you dragged its row somewhere else would be fighting you.
    ///
    /// Numbered past nine even though no chord goes that far, because the number is what the
    /// pane's position *is*. Zero when hidden or listed under its parent.
    pub place: usize,

    /// Where this pane sits among its own tab's panes, counting from one.
    ///
    /// The same position [`RosterPane::place`] is, read within one tab instead of down the
    /// whole window. Both are here because they answer different questions and a reader
    /// should not have to count rows to get the second: the sidebar reads down the list and
    /// wants the first, and anything scoped to a tab wants this.
    pub place_in_tab: usize,

    /// What to call this pane to somebody who did not open it.
    pub label: String,
    /// What its agent is working on, when that is worth a line of its own.
    ///
    /// Absent for most panes, and that is the design rather than a gap: a second line on
    /// every row doubles the height of a list whose whole value is being glanceable. See
    /// [`pane_subtitle`] for when one is drawn.
    pub subtitle: Option<String>,
    /// The name somebody gave this pane, if anybody has - the raw text, not the composed
    /// label above.
    ///
    /// Carried so that asking to rename a pane can start from what it is already called
    /// rather than from `zeno · claude`, which nobody typed. Absent means unnamed, which
    /// is what "has a name" is asked of without a sentinel.
    pub given_name: Option<String>,
    /// What the pane is called: the name somebody gave it, or its callsign. Absent only for a
    /// pane nobody named on a daemon from before callsigns.
    pub name: Option<String>,
    /// Its callsign (`otter`), whether or not somebody has named it since. Absent only on a
    /// daemon from before callsigns.
    ///
    /// Carried apart from `label` so that a row can draw it in a style of its own and keep it in
    /// view through a rename, since it is what reaches the pane (`docs/cli/overview.md`).
    pub callsign: Option<String>,
    /// What a row drawing `callsign` on its own puts after it: [`pane_beside_callsign`]. The
    /// same as `label` for a pane with no callsign.
    pub beside_callsign: String,
    /// The directory the pane is in, whole, as its daemon reports it. Empty when the daemon has
    /// none.
    ///
    /// Carried apart from `label`, which names a pane by what somebody called it and puts the
    /// directory in only for a pane nobody named.
    pub directory: String,
    /// Whether a region is showing it right now.
    ///
    /// Here rather than left to the shell to work out by comparing against the view: the two
    /// messages arrive separately and a shell joining them would render a pane as hidden for
    /// as long as they disagreed. It is also the thing the list is for - a pane nobody is
    /// showing is the one worth going to.
    pub on_screen: bool,
    /// Whether its agent can be compacted, as its daemon says: what a menu offering to compact it
    /// greys itself out on.
    pub compactable: bool,
    /// Whether its agent can be cleared, as its daemon says: what Clear Context greys itself
    /// out on.
    pub clearable: bool,
    /// The harness its daemon detected in it (`claude`), or `None` for a pane running no agent.
    ///
    /// What the window asks on before closing the pane: the same fact the label's harness suffix
    /// is made from, so a pane that reads `· claude` in the list is one that asks.
    pub agent: Option<String>,
    /// What its daemon would run to resume its agent's session, words joined by spaces, when it
    /// knows: what a menu offering to restart the agent greys itself out on, and what the window
    /// says before it restarts one.
    pub resumes_as: Option<String>,
    /// Whether it raises nothing for the person, as its daemon says.
    pub quiet: bool,
    /// The pane that made it as its helper, as its daemon says (MIP-7, Fencil:
    /// helper-relation-explicit-on-pane).
    pub parent: Option<PaneId>,
    /// The parent's row this helper is listed beneath ([`crate::helpers::nest`]).
    pub under: Option<PaneId>,
    /// Order among helpers on the attached daemons, independent of window and visibility.
    pub helper_order: usize,
    /// Whether the window's agent list lists this pane's helpers under its row, a line apiece,
    /// rather than only as pills on it. The window's to decide, like a tab's fold.
    pub helpers_open: bool,
    pub zoom_selected: bool,
    /// Whether its type takes keys before its program, so that the window asks before an input
    /// method sees one.
    pub has_type_keys: bool,
    pub type_notice: Option<crate::pane_type::TypeNotice>,
    /// What the menu items that start its type again are shown on.
    pub type_restarts: bool,
    /// What its type calls it, whether or not `beside_callsign` says so.
    pub type_title: Option<String>,
    /// Whether files dropped on it are for its type.
    pub takes_drops: bool,
}

fn roster_kind(pane: &Pane) -> PaneKind<crate::canvas::CanvasInfo> {
    match &pane.kind {
        PaneKind::Unknown => PaneKind::Unknown,
        PaneKind::Terminal => PaneKind::Terminal,
        PaneKind::Rows => PaneKind::Rows,
        PaneKind::Canvas(canvas) => PaneKind::Canvas(canvas.info.clone()),
        PaneKind::Conversation(target) => PaneKind::Conversation(target.clone()),
    }
}

/// What the next press names.
///
/// One value with three states rather than a scheme plus a flag, because the rule this holds
/// up is that a press means exactly one thing at a time. Split into two values, a reader would
/// have to combine them to answer "what does ⌘2 do", and two readers could combine them
/// differently.
///
/// **What a press names and what the sidebar draws are two questions now.** They used to be
/// one: the numbers sat wherever the next press could reach, so they moved between the tab
/// rows and a tab's pane rows as a chord was typed. A pane in a tab nobody was looking at
/// therefore had no readable address at all, which is what kan a_2LSUoy7dd took out. So
/// [`Numbering::on_tab`] and [`Numbering::on_pane`] answer the press, and
/// [`Numbering::chord_on_tab`] and [`Numbering::chord_on_pane`] answer the row - the second
/// pair built out of the first, so the two cannot drift.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Numbering {
    /// Every pane, counted down the whole window. A window holding one tab, where a pane's
    /// place in the window and its place in the tab are the same number.
    #[default]
    Panes,

    /// Every tab, counted across the window, waiting for a first press.
    Tabs,

    /// The panes inside one tab, after a first press named that tab.
    PanesIn(TabId),
}

impl Numbering {
    /// What the chords name, given the tab a press named and what exists.
    ///
    /// Derived from all three every time rather than remembered, so the order things happen in
    /// stops mattering: a tab that closed while a press had named it is simply not in the
    /// roster, and the answer falls back to numbering tabs. Deciding this once, at the moment
    /// an input arrived, is the shape of a bug this codebase has shipped before.
    ///
    /// **A window holding one tab numbers its panes.** ⌘1 would otherwise be
    /// spent naming the only tab there is, and reaching that tab's second pane would take ⌘1 ⌘2,
    /// a first press carrying no information every time, for as long as the window holds one tab
    /// (kan a_2Hx68fXqr). With one tab a pane's place down the whole window and its place inside
    /// that tab are the same number, so this is the same chord drawn with one press less.
    ///
    /// Said as `Panes` rather than as `PanesIn(the only tab)` for what follows from it. A
    /// numbering that says panes-inside-a-tab also says a chord is half-typed: the shell draws a
    /// number over every pane while one is, and ends the gesture when the modifier comes up. No
    /// chord has been typed here at all, so `PanesIn` would leave those numbers drawn over every
    /// pane forever.
    ///
    /// One tab in the *window*, not one tab on the machine the keyboard is on. Per machine the
    /// same key would mean different things depending on which column the keyboard sat in, with
    /// nothing on screen changing as it moved between them. Per window the meaning changes only
    /// when a second tab appears, which at least moves every number in the sidebar as it
    /// happens - and this function is handed the roster and knows nothing about the keyboard,
    /// which is the shape the other reading would have to break.
    pub fn of(named: Option<&TabId>, roster: &Roster) -> Numbering {
        if roster.numbered_tabs().count() == 1 {
            return Numbering::Panes;
        }
        match named {
            Some(key) if roster.numbered_tabs().any(|tab| &tab.id == key) => {
                Numbering::PanesIn(key.clone())
            }
            _ => Numbering::Tabs,
        }
    }

    /// Which ⌘N reaches this tab right now, if any does.
    pub fn on_tab(&self, tab: &RosterTab) -> Option<usize> {
        match self {
            Numbering::Tabs => (tab.place != 0).then_some(tab.place),
            _ => None,
        }
    }

    /// Which ⌘N reaches this pane right now, if any does.
    ///
    /// Takes the tab holding it because two of the three answers are about the tab rather
    /// than the pane, and a pane does not carry its own tab.
    pub fn on_pane(&self, tab: &RosterTab, pane: &RosterPane) -> Option<usize> {
        match self {
            Numbering::Panes => (pane.place != 0).then_some(pane.place),
            Numbering::Tabs => None,
            Numbering::PanesIn(key) => {
                (&tab.id == key && pane.place != 0).then_some(pane.place_in_tab)
            }
        }
    }

    /// The whole chord that reaches this tab, which is one press or none.
    ///
    /// This is the tab's place whether or not a press is outstanding,
    /// which is where it parts company with [`Numbering::on_tab`] above. ⌘4 stops meaning tab 4
    /// for as long as a press is outstanding, and saying so by taking the digit away would
    /// mean the sidebar's numbers move as a chord is typed - which is the thing kan
    /// a_2LSUoy7dd took out. What says it instead is [`Numbering::armed_on`], which the shell
    /// draws as emphasis rather than as position.
    pub fn chord_on_tab(&self, tab: &RosterTab) -> Chord {
        match self {
            Numbering::Panes => Chord::none(),
            Numbering::Tabs | Numbering::PanesIn(_) => {
                Chord::naming_tab(Numbering::Tabs.on_tab(tab))
            }
        }
    }

    /// The whole chord that reaches this pane, in the order the presses are made.
    ///
    /// Composed from the same two functions [`Roster::numbered`] resolves a press through, one
    /// numbering at a time, so a chord drawn beside a row is by construction the presses that
    /// reach it. A second implementation of "what gets you there" is the disagreement the
    /// numbers exist to prevent.
    ///
    /// Nothing here consults what has already been pressed. That is the point: a pane in a tab
    /// nobody is looking at has a readable address, and the address does not change under
    /// somebody reading it.
    pub fn chord_on_pane(&self, tab: &RosterTab, pane: &RosterPane) -> Chord {
        if !pane.shown_in_sidebar() {
            return Chord::none();
        }
        match self {
            Numbering::Panes => Chord::naming_pane(Numbering::Panes.on_pane(tab, pane)),
            Numbering::Tabs | Numbering::PanesIn(_) => {
                let Chord { tab: Some(first), .. } = self.chord_on_tab(tab) else {
                    // No press reaches the tab, so no sequence reaches anything inside it. Said
                    // as nothing at all rather than as a pane press alone: a lone second digit
                    // is a keystroke that would land somewhere else entirely.
                    return Chord::none();
                };
                if !tab.arms() {
                    // The press that reaches the tab lands on its only pane and stops, so it is
                    // the whole chord. Drawing a second digit here would name another tab.
                    return Chord { tab: Some(first), pane: None };
                }
                let second = Numbering::PanesIn(tab.id.clone()).on_pane(tab, pane);
                Chord::within(first, second)
            }
        }
    }

    /// Whether the next press names a pane inside this tab.
    ///
    /// What a window says instead of moving its numbers. True for exactly one tab, and only
    /// while a press is outstanding.
    pub fn armed_on(&self, tab: &RosterTab) -> bool {
        matches!(self, Numbering::PanesIn(key) if key == &tab.id)
    }
}

/// The presses that reach one row, in the order a hand makes them.
///
/// Two named presses rather than a list, because two is as deep as a chord goes and a
/// `Vec` would make every reader handle lengths neither can produce.
///
/// **A press outside ⌘1 to ⌘9 is no press at all**, and takes the rest of the chord with it.
/// Those places exist as positions - a window holds a tenth pane, and the roster numbers it -
/// but no chord reaches them, and half a chord drawn beside a row is worse than none: it is a
/// keystroke that looks like it goes there and goes somewhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Chord {
    /// The press that names the tab. None in a window of one tab,
    /// where one press names a pane and no press names a tab.
    pub tab: Option<usize>,

    /// The press that names the pane: inside its tab, or down the whole window when the window
    /// holds one tab.
    pub pane: Option<usize>,
}

impl Chord {
    /// Nothing reaches this row.
    fn none() -> Chord {
        Chord::default()
    }

    /// One press, naming a tab.
    fn naming_tab(tab: Option<usize>) -> Chord {
        Chord { tab: tab.filter(|&place| Chord::reachable(place)), pane: None }
    }

    /// One press, naming a pane.
    fn naming_pane(pane: Option<usize>) -> Chord {
        Chord { tab: None, pane: pane.filter(|&place| Chord::reachable(place)) }
    }

    /// A tab's press and a pane's inside it, where an unreachable second leaves neither.
    fn within(tab: usize, pane: Option<usize>) -> Chord {
        match pane.filter(|&place| Chord::reachable(place)) {
            Some(pane) => Chord { tab: Some(tab), pane: Some(pane) },
            None => Chord::none(),
        }
    }

    /// Whether a place is one of the nine a chord can name.
    fn reachable(place: usize) -> bool {
        (1..=9).contains(&place)
    }
}

/// Where a numbered chord lands, and what the press after it will name.
///
/// The second half is why this is not just a pane: reaching a tab has to leave the numbering
/// somewhere different from where it found it, and only whatever resolved the chord knows
/// that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Landing<'a> {
    /// This pane, and the numbering stays where it was.
    Pane(&'a RosterPane),

    /// This tab, landing on the pane named, and its panes are what gets numbered next.
    Tab(&'a RosterTab, &'a RosterPane),
}

impl Landing<'_> {
    /// The pane the keyboard goes to, which every landing has one of.
    pub fn pane(&self) -> &RosterPane {
        match self {
            Landing::Pane(pane) | Landing::Tab(_, pane) => pane,
        }
    }

    /// The tab this press named, for the press after it to count inside.
    ///
    /// `None` after landing on a pane, so the next press starts over at whatever the window
    /// numbers first. That is what keeps the sequence two deep: three ⌘2s in a row are the
    /// second tab, its second pane, and the second tab again, rather than descending into
    /// something with no third level to descend into.
    ///
    /// `None` too for a tab that does not arm, which is [`RosterTab::arms`] and its reasons.
    pub fn named(&self) -> Option<TabId> {
        match self {
            Landing::Pane(_) => None,
            Landing::Tab(tab, _) if !tab.arms() => None,
            Landing::Tab(tab, _) => Some(tab.id.clone()),
        }
    }
}

/// Which way a step along a list goes: the window's tabs, or the rows of its agent list.
///
/// Two directions and no more, unlike [`crate::composition::Step`]. Both are lists and not
/// arrangements - nothing is to the left of a tab - so the four geometric directions have
/// nothing to mean here. Both wrap, because a list has no edge worth bumping against and
/// between them they have to reach every tab and row: that reachability is the whole reason
/// these exist, since a pane in a tab no region shows can otherwise be reached only by mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStep {
    Next,
    Previous,
}

impl TabStep {
    /// The name a chord, a menu item and a CLI all spell it with.
    pub fn parse(name: &str) -> Option<TabStep> {
        match name {
            "next" => Some(TabStep::Next),
            "previous" => Some(TabStep::Previous),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TabStep::Next => "next",
            TabStep::Previous => "previous",
        }
    }

    /// Every step there is, so a test can assert nothing has been left unspelled.
    pub const ALL: [TabStep; 2] = [TabStep::Next, TabStep::Previous];
}

impl Roster {
    /// Builds the list from every followed daemon's mirror.
    ///
    /// A closure rather than a map of mirrors, for the same reason [`crate::composition::View`]
    /// takes one: in a running app each mirror is behind its own lock, and only the caller
    /// knows how to hold them.
    ///
    /// Daemons come in the order their regions sit in the window, so the list reads down the
    /// side in the order the panes read across it, and a daemon with no region on screen
    /// follows. Sorting by id instead would be stable and arbitrary - the window is right
    /// there, and a list that disagreed with it would be one more thing to reconcile by eye.
    pub fn of<'a>(
        composition: &Composition,
        mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
        showing: &BTreeSet<PaneKey>,
    ) -> Roster {
        Roster::with_window_floats(composition, mirror, showing, &[])
    }

    /// [`Roster::of`], for a window with `floats` over it: the panes floating over the window
    /// whichever tab it shows, from the back of their stack. Each is listed apart from the
    /// tabs, and keeps its helpers under it as a pane in a tab does.
    pub fn with_window_floats<'a>(
        composition: &Composition,
        mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
        showing: &BTreeSet<PaneKey>,
        floats: &[crate::composition::workspace::WindowFloat],
    ) -> Roster {
        let on_screen = composition.showing().cloned();
        let window_floating = window_float_rows(floats, &mirror);

        let mut tabs: Vec<RosterTab> = composition
            .tabs()
            .map(|tab| {
                let panes: Vec<RosterPane> = tab_panes(tab, &mirror)
                    .into_iter()
                    .enumerate()
                    .map(|(at, (daemon, pane))| {
                        let mut row = pane_row(&daemon, pane, at + 1, false);
                        row.on_screen = showing.contains(&row.key);
                        row.zoom_selected = composition.zoom_selection.contains(&pane.id);
                        row.floating = mirror(&daemon)
                            .and_then(|held| held.tab(&pane.tab))
                            .and_then(|tab| {
                                tab.copy.floating.iter().enumerate().find(|(_, float)| {
                                    float.daemon.is_none() && float.pane == pane.id
                                })
                            })
                            .map(|(stack_index, float)| crate::floating::Placement {
                                bounds: float.bounds,
                                minimized: float.minimized,
                                stack_index,
                            });
                        row
                    })
                    .collect();
                // A tab spanning two machines holds its name on each, and the part with the
                // highest generation has the current one; a lagging part is renamed when its
                // daemon reconnects (MIP-3, section 2).
                let parts = || tab.daemons().filter_map(|daemon| mirror(daemon)?.tab(&tab.id));
                let own = parts().max_by_key(|part| part.generation);
                let name = own.and_then(tab_name);
                let zoomed_pane_ids = parts()
                    .max_by_key(|part| part.layout_generation)
                    .map(|part| part.copy_zoomed.clone())
                    .unwrap_or_default();
                let tab_tile_count = panes.iter().filter(|pane| pane.floating.is_none()).count();
                RosterTab {
                    id: tab.id.clone(),
                    folded: false,
                    zoomed_pane_ids,
                    tab_tile_count,
                    daemons: tab.daemons().cloned().collect(),
                    place: 0,
                    label: name.unwrap_or_default().to_string(),
                    on_screen: on_screen.as_ref() == Some(&tab.id),
                    given_name: name.map(str::to_string),
                    color: tab_color(parts()),
                    panes,
                }
            })
            .collect();

        let machines = composition
            .daemons()
            .map(|daemon| {
                let held = mirror(&daemon.id);
                RosterMachine {
                    id: daemon.id.clone(),
                    health: held.map_or(Health::Disconnected, Mirror::health),
                    panes: held.map_or(0, |held| held.panes_by_id().len()),
                    restarted: held
                        .filter(|held| held.restart_outstanding())
                        .and_then(Mirror::last_restart)
                        .map(crate::mirror::Restart::summary),
                    home: held.and_then(Mirror::home).map(str::to_string),
                }
            })
            .collect();

        let mut hidden = hidden_tabs(composition, &mirror);
        nest_helpers(&mut tabs, &mut hidden, &window_floating, &mirror);
        let helper_order = helper_order(composition, &mirror);
        if !helper_order.is_empty() {
            for pane in tabs.iter_mut().chain(hidden.iter_mut()).flat_map(|tab| &mut tab.panes) {
                pane.helper_order = helper_order.get(pane.key.pane.as_str()).copied().unwrap_or(0);
            }
        }

        number_tabs(&mut tabs);

        Roster { tabs, machines, hidden, quick_terminal: None, window_floating }
    }

    /// Every tab in the window, in the order the window steps through them.
    pub fn tabs(&self) -> impl Iterator<Item = &RosterTab> {
        self.tabs.iter()
    }

    /// The tabs with captions and places in the agent list.
    pub fn numbered_tabs(&self) -> impl Iterator<Item = &RosterTab> {
        self.tabs().filter(|tab| tab.place != 0)
    }

    /// Every pane held by the window, in the order of its tabs and their splits.
    pub fn panes(&self) -> impl Iterator<Item = &RosterPane> {
        self.tabs().flat_map(|tab| tab.panes.iter())
    }

    /// The pane at a given place in the order, counting from one.
    ///
    /// What `zeno focus --place` goes to. `None` for a place past the end: landing on the last
    /// pane instead would send a stale place somewhere different every time a pane opened.
    pub fn at(&self, place: usize) -> Option<&RosterPane> {
        self.panes().find(|pane| pane.place != 0 && pane.place == place)
    }

    /// Where the numbered chord for `place` lands, under the numbering in force.
    ///
    /// Answered by looking for the row carrying that number rather than by indexing into
    /// whatever is being counted. Slower by a walk of fifteen rows, and worth it: it is the
    /// same pair of functions the sidebar draws its numbers from, so the number you can see
    /// beside a row is by construction the number that reaches it. A second implementation
    /// here would be a second place that rule lives, and the two would eventually disagree.
    ///
    /// `None` for a place past the end of whatever is being counted, which is what ⌘9 means
    /// in a window of two. Doing nothing is the answer in every branch, for the reason
    /// [`Roster::at`] gives: a chord that landed elsewhere once the list grew would mean
    /// something different every time a pane opened. An armed tab that has since closed lands
    /// here too, which is what un-arms it.
    pub fn numbered(&self, numbering: &Numbering, place: usize) -> Option<Landing<'_>> {
        for tab in self.numbered_tabs() {
            if numbering.on_tab(tab) == Some(place) {
                // A tab with no panes has nothing for the keyboard to land on, so the chord
                // does nothing rather than arming a tab you cannot then get into.
                return tab
                    .panes
                    .iter()
                    .find(|pane| pane.shown_in_sidebar())
                    .map(|pane| Landing::Tab(tab, pane));
            }
            if let Some(pane) =
                tab.panes.iter().find(|pane| numbering.on_pane(tab, pane) == Some(place))
            {
                return Some(Landing::Pane(pane));
            }
        }
        None
    }

    /// Where the keyboard goes when stepping one tab from the one it is on.
    ///
    /// Wraps, unlike the four geometric directions and like next and previous pane: this is
    /// the guarantee that every tab is reachable, and a step that silently did nothing at the
    /// end of the list is indistinguishable from a dead key.
    ///
    /// Stepping from a tab that is not in the list - nothing focused, or a tab that closed
    /// while the keystroke was in flight - goes to the end it came from rather than refusing,
    /// on the same terms as [`crate::composition::View::step`].
    pub fn step(&self, from: Option<&TabId>, direction: TabStep) -> Option<&RosterTab> {
        let order: Vec<&RosterTab> = self.tabs().collect();
        let at = from.and_then(|key| order.iter().position(|tab| &tab.id == key));
        match at {
            Some(at) => {
                let step = match direction {
                    TabStep::Next => 1,
                    TabStep::Previous => order.len().checked_sub(1)?,
                };
                order.get((at + step) % order.len()).copied()
            }
            None => match direction {
                TabStep::Next => order.first().copied(),
                TabStep::Previous => order.last().copied(),
            },
        }
    }
}

impl Roster {
    /// Where the keyboard goes when stepping one row down or up the agent list, across tabs.
    ///
    /// The rows are the panes the list draws, in its order: each numbered tab's panes, each
    /// followed by its helpers when its row lists them. A folded tab's panes, the Hidden
    /// section and helpers shown only as pills are stepped over, since the list draws no row to
    /// land on. Wraps, as [`Roster::step`] does.
    ///
    /// Stepping from a pane the list draws no row for - a helper in pills, a pane in a folded
    /// tab or hidden - continues from where its row would be, so the step from a helper in
    /// pills goes to the row after its parent's, or back to its parent. From a pane that is not
    /// in the roster at all, or from nothing, it goes to the end it came from.
    pub fn step_in_list(&self, from: Option<&PaneKey>, direction: TabStep) -> Option<&RosterPane> {
        let rows = self.list_rows();
        let at = from.and_then(|key| rows.iter().position(|(pane, _)| &pane.key == key));
        let listed = |index: &usize| rows[*index].1;
        let count = rows.len();
        let found = match (at, direction) {
            (Some(at), TabStep::Next) => (1..=count).map(|ahead| (at + ahead) % count).find(listed),
            (Some(at), TabStep::Previous) => {
                (1..=count).map(|back| (at + count - back) % count).find(listed)
            }
            (None, TabStep::Next) => (0..count).find(listed),
            (None, TabStep::Previous) => (0..count).rev().find(listed),
        };
        found.map(|index| rows[index].0)
    }

    /// Every pane in the agent list's order, each with whether the list draws a row for it.
    ///
    /// The order `SidebarModel.rows` draws in the macOS shell. Panes the list draws no row for
    /// are kept in their place, so that a step from one of them knows where it is.
    fn list_rows(&self) -> Vec<(&RosterPane, bool)> {
        let mut under: BTreeMap<&PaneId, Vec<&RosterPane>> = BTreeMap::new();
        for pane in self.tabs.iter().chain(&self.hidden).flat_map(|tab| &tab.panes) {
            if let Some(parent) = &pane.under {
                under.entry(parent).or_default().push(pane);
            }
        }
        for helpers in under.values_mut() {
            helpers.sort_by_key(|helper| helper.helper_order);
        }
        let mut rows = Vec::new();
        for tab in self.numbered_tabs() {
            for pane in tab.panes.iter().filter(|pane| pane.under.is_none()) {
                list_pane(pane, !tab.folded, &under, &mut rows);
            }
        }
        // After the tabs and before the hidden ones, where the list draws them.
        for pane in &self.window_floating {
            list_pane(pane, true, &under, &mut rows);
        }
        for pane in self.hidden.iter().flat_map(|tab| &tab.panes) {
            if pane.under.is_none() {
                list_pane(pane, false, &under, &mut rows);
            }
        }
        rows
    }
}

fn list_pane<'a>(
    pane: &'a RosterPane,
    shown: bool,
    under: &BTreeMap<&PaneId, Vec<&'a RosterPane>>,
    rows: &mut Vec<(&'a RosterPane, bool)>,
) {
    let listed = shown && pane.shown_in_sidebar();
    rows.push((pane, listed));
    helpers_of(pane, under, listed && pane.helpers_open, rows);
}

/// Every helper listed under `parent`, a helper's own after it, in the order they were made.
fn helpers_of<'a>(
    parent: &RosterPane,
    under: &BTreeMap<&PaneId, Vec<&'a RosterPane>>,
    listed: bool,
    rows: &mut Vec<(&'a RosterPane, bool)>,
) {
    for helper in under.get(&parent.key.pane).into_iter().flatten() {
        rows.push((helper, listed && helper.shown_in_sidebar()));
        helpers_of(helper, under, listed, rows);
    }
}

/// Every hidden tab the window's daemons hold, a tab spanning machines once, in the order the
/// daemons are attached and then the order each opened its tabs.
///
/// A hidden tab nobody named has an empty label rather than a number, since nothing places it,
/// and is listed under a heading that already says what it is.
fn hidden_tabs<'a>(
    composition: &Composition,
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> Vec<RosterTab> {
    let mut hidden: Vec<RosterTab> = Vec::new();
    for daemon in composition.daemons() {
        let Some(held) = mirror(&daemon.id) else { continue };
        for part in held.tabs().filter(|tab| tab.hidden) {
            let panes = ordered_panes(held, &part.id);
            if panes.iter().any(|pane| pane.quick_terminal || pane.window_float.is_some()) {
                continue;
            }
            let at = if let Some(at) = hidden.iter().position(|tab| tab.id == part.id) {
                at
            } else {
                let name = tab_name(part);
                hidden.push(RosterTab {
                    id: part.id.clone(),
                    folded: false,
                    zoomed_pane_ids: part.copy_zoomed.clone(),
                    tab_tile_count: part.root.as_ref().map_or(0, |tree| tree.panes().len()),
                    daemons: Vec::new(),
                    place: 0,
                    label: name.unwrap_or_default().to_string(),
                    on_screen: false,
                    given_name: name.map(str::to_string),
                    color: None,
                    panes: Vec::new(),
                });
                hidden.len() - 1
            };
            let tab = &mut hidden[at];
            tab.daemons.push(daemon.id.clone());
            for pane in panes {
                tab.panes.push(pane_row(&daemon.id, pane, tab.panes.len() + 1, false));
            }
        }
    }
    for tab in &mut hidden {
        tab.color = tab_color(tab.daemons.iter().filter_map(|daemon| mirror(daemon)?.tab(&tab.id)));
    }
    hidden
}

impl RosterPane {
    pub fn shown_in_sidebar(&self) -> bool {
        self.show_in_sidebar.unwrap_or(true)
    }

    pub fn quick_terminal(daemon: &DaemonId, pane: &Pane, visible: bool) -> RosterPane {
        let mut row = pane_row(daemon, pane, 0, visible);
        row.label = "Quick Terminal".to_string();
        row
    }

    /// The row of a pane floating over the window, with where it floats.
    fn window_float(
        daemon: &DaemonId,
        pane: &Pane,
        placement: crate::floating::Placement,
    ) -> RosterPane {
        let mut row = pane_row(daemon, pane, 0, !placement.minimized);
        row.floating = Some(placement);
        row
    }
}

fn pane_row(daemon: &DaemonId, pane: &Pane, place_in_tab: usize, on_screen: bool) -> RosterPane {
    let beside_callsign = pane_beside_callsign(pane);
    let label =
        label_with_callsign(pane, &beside_callsign).unwrap_or_else(|| beside_callsign.clone());
    RosterPane {
        show_in_sidebar: pane.show_in_sidebar,
        kind: roster_kind(pane),
        pane_type: pane.pane_type.clone(),
        floating: None,
        key: PaneKey::new(daemon, &pane.id),
        place: 0,
        place_in_tab,
        subtitle: pane_subtitle(pane, &label),
        label,
        given_name: given_name(pane.name.as_deref()),
        color: pane.color.clone(),
        name: pane_name(pane).map(str::to_string),
        callsign: pane_callsign(pane).map(str::to_string),
        beside_callsign,
        directory: pane.cwd.clone(),
        on_screen,
        compactable: pane.compactable,
        clearable: pane.clearable,
        agent: detected_harness(pane),
        resumes_as: resumes_as(pane),
        quiet: pane.quiet,
        parent: pane.parent.clone(),
        under: None,
        helper_order: 0,
        helpers_open: false,
        zoom_selected: false,
        has_type_keys: pane.type_facts.takes_all_keys || !pane.type_facts.keys.is_empty(),
        takes_drops: pane.type_facts.takes_drops,
        type_notice: pane.type_facts.notice.clone(),
        type_restarts: pane.type_facts.restarts,
        type_title: type_title(pane).map(str::to_string),
    }
}

fn tab_color<'a>(parts: impl Iterator<Item = &'a crate::mirror::backend::Tab>) -> Option<String> {
    parts.max_by(|a, b| a.color.cmp(&b.color)).and_then(|part| part.color.value.clone())
}

// The mirrors cover every window. Using the local parts keeps the ranks the same when the
// CLI combines several windows, or when a spanning tab changes which parts are visible.
fn helper_order<'a>(
    composition: &Composition,
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> BTreeMap<&'a str, usize> {
    let mut helpers = Vec::new();
    for daemon in composition.daemons() {
        let Some(held) = mirror(&daemon.id) else { continue };
        let tabs: BTreeSet<_> =
            held.panes_by_id().filter(|pane| pane.parent.is_some()).map(|pane| &pane.tab).collect();
        for tab in tabs {
            helpers.extend(
                ordered_panes(held, tab)
                    .into_iter()
                    .filter(|pane| pane.parent.is_some())
                    .map(|pane| (tab.as_str(), daemon.id.as_str(), pane.id.as_str())),
            );
        }
    }
    crate::helpers::order(helpers)
}

fn number_tabs(tabs: &mut [RosterTab]) {
    let mut tab_place = 0;
    let mut pane_place = 0;
    for tab in tabs {
        let mut shown = tab.panes.iter().filter(|pane| pane.shown_in_sidebar()).peekable();
        if !tab.panes.is_empty() && shown.peek().is_none() {
            if tab.label.is_empty() {
                tab.label = tab.id.to_string();
            }
            continue;
        }
        if !tab.panes.is_empty() && shown.all(|pane| pane.under.is_some()) {
            if tab.label.is_empty() {
                tab.label = "Helpers".to_string();
            }
            continue;
        }
        tab_place += 1;
        tab.place = tab_place;
        if tab.label.is_empty() {
            tab.label = format!("Tab {tab_place}");
        }
        for (index, pane) in tab.panes.iter_mut().filter(|pane| pane.shown_in_sidebar()).enumerate()
        {
            pane.place_in_tab = index + 1;
            if pane.under.is_none() {
                pane_place += 1;
                pane.place = pane_place;
            }
        }
    }
}

/// The rows of the panes floating over a window, for each one a machine that answers holds.
fn window_float_rows<'a>(
    floats: &[crate::composition::workspace::WindowFloat],
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> Vec<RosterPane> {
    let row = |(stack_index, float): (usize, &crate::composition::workspace::WindowFloat)| {
        let pane = mirror(&float.pane.daemon)?.pane(&float.pane.pane)?;
        let placement = crate::floating::Placement {
            bounds: float.bounds,
            minimized: float.minimized,
            stack_index,
        };
        Some(RosterPane::window_float(&float.pane.daemon, pane, placement))
    };
    floats.iter().enumerate().filter_map(row).collect()
}

/// A separate tab holding only one pane's helpers stays under their parent when shown.
fn nest_helpers<'a>(
    tabs: &mut [RosterTab],
    hidden: &mut [RosterTab],
    window_floating: &[RosterPane],
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) {
    if !tabs
        .iter()
        .chain(hidden.iter())
        .flat_map(|tab| &tab.panes)
        .any(|pane| pane.parent.is_some())
    {
        return;
    }
    let under: BTreeMap<PaneId, PaneId> = {
        // A pane floating over the window is on its screen as much as one in a tab.
        let shown: BTreeSet<&PaneId> = tabs
            .iter()
            .flat_map(|tab| tab.panes.iter())
            .chain(window_floating)
            .filter(|pane| pane.shown_in_sidebar())
            .map(|pane| &pane.key.pane)
            .collect();
        let listed: Vec<&str> = shown
            .iter()
            .copied()
            .chain(
                hidden
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .filter(|pane| pane.shown_in_sidebar())
                    .map(|pane| &pane.key.pane),
            )
            .map(PaneId::as_str)
            .collect();
        let parents: Vec<(&str, Option<&str>)> = tabs
            .iter()
            .filter(|tab| {
                let hidden_part = hidden.iter().find(|part| part.id == tab.id);
                is_helpers_tab(tab, hidden_part, &shown, mirror)
            })
            .chain(hidden.iter())
            .flat_map(|tab| tab.panes.iter())
            .map(|pane| (pane.key.pane.as_str(), pane.parent.as_ref().map(PaneId::as_str)))
            .collect();
        crate::helpers::nest(&listed, &parents)
            .into_iter()
            .map(|nested| (PaneId::from(nested.helper), PaneId::from(nested.under)))
            .collect()
    };
    for pane in tabs.iter_mut().chain(hidden.iter_mut()).flat_map(|tab| tab.panes.iter_mut()) {
        pane.under = under.get(&pane.key.pane).cloned();
    }
}

fn is_helpers_tab<'a>(
    tab: &RosterTab,
    hidden_part: Option<&RosterTab>,
    shown: &BTreeSet<&PaneId>,
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> bool {
    let Some(parent) = tab.panes.first().and_then(|pane| pane.parent.as_ref()) else {
        return false;
    };
    if !shown.contains(parent) {
        return false;
    }
    // A spanning tab can be partly hidden while its daemons answer Show or Hide.
    let panes = || tab.panes.iter().chain(hidden_part.into_iter().flat_map(|part| &part.panes));
    let mut daemons =
        tab.daemons.iter().chain(hidden_part.into_iter().flat_map(|part| &part.daemons));
    let listed = |id: &PaneId| panes().any(|pane| &pane.key.pane == id);
    panes().all(|pane| pane.parent.as_ref() == Some(parent) && &pane.key.pane != parent)
        && daemons.all(|daemon| {
            mirror(daemon)
                .filter(|held| held.is_complete())
                .and_then(|held| held.tab(&tab.id))
                .is_some_and(|part| {
                    part.copy.root.as_ref().is_none_or(|root| copy_is_listed(root, &listed))
                        && part.copy.floating.iter().all(|float| listed(&float.pane))
                })
        })
}

/// A saved copy can name an unreachable pane or use an old daemon alias. Pane IDs are global.
fn copy_is_listed(copy: &CopyNode, listed: &impl Fn(&PaneId) -> bool) -> bool {
    match copy {
        CopyNode::Own(pane) | CopyNode::Foreign { pane, .. } => listed(pane),
        CopyNode::Split { first, second, .. } => {
            copy_is_listed(first, listed) && copy_is_listed(second, listed)
        }
    }
}

/// What somebody named a tab, trimmed, and nothing for a tab nobody named.
///
/// **A tab nobody has named is captioned `Tab <place>`, which Zeno writes rather than reads.**
/// Zeno's own place counts across the whole window, so the caption is unique and agrees with
/// the order the list is read in, where two machines would each have a first tab.
fn tab_name(tab: &crate::mirror::backend::Tab) -> Option<&str> {
    tab.label.as_deref().map(str::trim).filter(|name| !name.is_empty())
}

/// Trims a backend's answer and reads blank as absent, so "has a name" is one question.
fn given_name(name: Option<&str>) -> Option<String> {
    trimmed_name(name).map(str::to_string)
}

fn trimmed_name(name: Option<&str>) -> Option<&str> {
    name.map(str::trim).filter(|name| !name.is_empty())
}

/// The command a pane's agent would be restarted with, for a person to read rather than to run:
/// its words joined by spaces, unquoted.
fn resumes_as(pane: &Pane) -> Option<String> {
    pane.resume.as_ref().map(|resume| resume.command.join(" "))
}

/// A tab's panes on every machine it spans, in the reading order of the tree the window draws,
/// which interleaves machines once a pane sits above or beside another machine's (MIP-8, section
/// 5). A pane the merged tree does not name yet follows, in the order of its machine's region.
/// A tab on one machine is that machine's tree, with nothing to merge.
fn tab_panes<'a>(
    tab: &ZenoTab,
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> Vec<(DaemonId, &'a Pane)> {
    let shown = |daemon: &DaemonId| {
        let held = mirror(daemon)?;
        held.tab(&tab.id).is_none_or(|part| !part.hidden).then_some(held)
    };
    let by_region = || {
        tab.regions().filter_map(|region| Some((&region.daemon, shown(&region.daemon)?))).flat_map(
            |(daemon, held)| {
                ordered_panes(held, &tab.id).into_iter().map(move |pane| (daemon.clone(), pane))
            },
        )
    };
    if !spanning::spans(tab, mirror) {
        return by_region().collect();
    }
    let (parts, settled) = spanning::parts_of(tab, mirror, |_| false, |_| false, |_| false);
    let Some(merged) = spanning::merge(&parts, &settled) else { return by_region().collect() };
    let mut panes: Vec<(DaemonId, &'a Pane)> = merged
        .tree
        .iter()
        .flat_map(spanning::SpanNode::leaves)
        .chain(merged.floating.iter().map(|float| (&float.pane, &float.daemon)))
        .filter_map(|(pane, daemon)| {
            let held = shown(daemon)?.pane(pane).filter(|held| held.tab == tab.id)?;
            Some((daemon.clone(), held))
        })
        .collect();
    for (daemon, pane) in by_region() {
        if !panes.iter().any(|(_, listed)| listed.id == pane.id) {
            panes.push((daemon, pane));
        }
    }
    panes
}

/// One machine's panes in a tab, in the order they are laid out.
///
/// The tree decides, so the list reads the way the splits do. A tab whose tree has not
/// arrived, or whose tree disagrees with the panes it holds, falls back to the pane list in
/// its own order - the panes exist and belong on the list either way, and an arrangement
/// nobody has described yet is not a reason to hide them (`architecture.md`, a tree that
/// disagrees with its tab is not an arrangement).
fn ordered_panes<'a>(mirror: &'a Mirror, tab: &TabId) -> Vec<&'a Pane> {
    let in_arrival_order = || mirror.panes_in_tab(tab).collect();
    let Some(layout) = mirror.tab(tab) else { return in_arrival_order() };
    let arranged = layout.local_members();
    if arranged.len() != mirror.panes_by_id().filter(|pane| &pane.tab == tab).count() {
        return in_arrival_order();
    }
    let mut ordered = Vec::with_capacity(arranged.len());
    for id in arranged {
        let Some(pane) = mirror.pane(id).filter(|pane| &pane.tab == tab) else {
            return in_arrival_order();
        };
        ordered.push(pane);
    }
    ordered
}

/// What to call a pane to somebody who did not open it.
///
/// **A name somebody gave it wins**, because it is the only line here that was written by a
/// person for this pane rather than derived from where it happens to be. It also survives a
/// daemon restart, which the harness below does not: the daemon writes a name down (MIP-3,
/// section 2; Fencil: daemon-state-file-persistence).
///
/// Failing that, the directory first, because for a window full of coding agents that is
/// what tells two panes apart - the names are `p1w3r07bsd` and `p1w3r0ab2n`, which say
/// nothing. The harness follows when one was detected, because "which of these is the one
/// running claude" is the other question asked of a list like this.
///
/// The id is the last resort rather than the first, and it is better than an empty row: a
/// pane with no directory is still a pane somebody has to be able to point at.
///
/// Public because a notification names a pane too, and it has to be the same name. Building
/// a whole roster to read one row would lock every attached daemon for a banner.
///
/// **A pane nobody named leads with its callsign**, because it is what you type to reach the
/// pane, and keeps the directory and the harness after it, because a callsign says nothing
/// about the work and those are what tell fifteen rows apart.
pub fn pane_label(pane: &Pane) -> String {
    let beside = pane_beside_callsign(pane);
    label_with_callsign(pane, &beside).unwrap_or(beside)
}

fn label_with_callsign(pane: &Pane, beside: &str) -> Option<String> {
    let callsign = pane_callsign(pane).filter(|_| trimmed_name(pane.name.as_deref()).is_none())?;
    Some(if beside.is_empty() { callsign.to_string() } else { format!("{callsign} · {beside}") })
}

/// What a row draws beside the callsign. An unnamed pane uses the title its type gives it, or else
/// its canvas title, conversation group, or its terminal's directory and harness, according to its
/// kind.
///
/// An agent's pane says its directory and harness whatever its type is, since those tell agents
/// apart.
///
/// The label is built from this, so the two cannot come to disagree about anything but the
/// callsign.
pub fn pane_beside_callsign(pane: &Pane) -> String {
    if let Some(name) = given_name(pane.name.as_deref()) {
        return name;
    }
    let harness = pane.agent.as_deref().filter(|agent| !agent.is_empty());
    if let (Some(title), None) = (type_title(pane), harness) {
        return title.to_string();
    }
    if let Some(canvas) = pane.kind.canvas() {
        return canvas.info.title.clone();
    }
    if let Some(group) = pane.kind.conversation() {
        return group.group.clone();
    }
    if pane.kind == PaneKind::Rows {
        return String::new();
    }
    // With no directory, a callsign is enough to point at the pane by, where the id it would fall
    // back to says nothing a reader can use.
    if pane_callsign(pane).is_some() && pane.cwd.trim_end_matches('/').is_empty() {
        return harness.unwrap_or_default().to_string();
    }
    let directory = pane_directory(pane);
    match harness {
        Some(agent) => format!("{directory} · {agent}"),
        None => directory.to_string(),
    }
}

fn type_title(pane: &Pane) -> Option<&str> {
    Some(pane.type_facts.title.trim()).filter(|title| !title.is_empty())
}

/// A pane's callsign, if it has one.
fn pane_callsign(pane: &Pane) -> Option<&str> {
    pane.callsign.as_deref().filter(|callsign| !callsign.is_empty())
}

/// What a pane is called: the name somebody gave it, or failing that its callsign. The daemon's
/// own reading of a record (`zeno_daemon_proto::Pane::name`)
/// says the same, which it has to: a name is an address.
pub fn pane_name(pane: &Pane) -> Option<&str> {
    trimmed_name(pane.name.as_deref()).or_else(|| pane_callsign(pane))
}

fn pane_directory(pane: &Pane) -> &str {
    let directory = pane.cwd.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    if directory.is_empty() { pane.id.as_str() } else { directory }
}

/// The harness detected in a pane, when its daemon has named one.
fn detected_harness(pane: &Pane) -> Option<String> {
    pane.agent.as_deref().filter(|agent| !agent.is_empty()).map(str::to_string)
}

/// The second line of a pane's row: what its agent is working on, when that is worth a line.
///
/// The founding promise is that fifteen panes can be told apart at a glance, and fifteen rows
/// reading `<directory> · claude` cannot do it. A harness already publishes what it is doing
/// as its terminal title, so the material is there - the decision is when drawing it earns
/// the height, and it is made here rather than in a sidebar so that the CLI and an agent get
/// the same answer as the window (`architecture.md`, attention routing).
///
/// **Only a pane with a detected harness gets one.** A plain shell sets a title too, and
/// oh-my-zsh's default is `<user>@<host>:<path>` - the row's own first line, spelled longer.
/// Suppressing that by matching on shell prompt conventions would be a guess about somebody's
/// dotfiles; requiring a harness is a fact the daemon reports. What it costs is stated rather
/// than hidden: a pane running something that titles itself usefully, in which the daemon
/// recognized no agent, stays on one line.
///
/// **And only when it says something the first line does not.** A harness that titles itself
/// after the directory - which Claude does - would otherwise draw the same word twice at
/// double the height.
/// `label` is what the row's first line ended up saying, passed in rather than composed again:
/// this runs once per pane on every roster, which is once per title change across the window.
///
/// A question of the pane's type comes before any of that, agent or not: it is why the pane reads
/// blocked.
///
/// Public on the same terms as [`pane_label`], and for the same caller.
pub fn pane_subtitle(pane: &Pane, label: &str) -> Option<String> {
    if let Some(asks) = &pane.asks {
        return Some(asks.said());
    }
    let agent = pane.agent.as_deref().filter(|agent| !agent.is_empty())?;
    let title = pane.title.as_deref().map(str::trim).filter(|title| !title.is_empty())?;

    let repeats = |said: &str| said.eq_ignore_ascii_case(title);
    let already_said = repeats(label)
        || repeats(pane_directory(pane))
        || repeats(pane.cwd.trim_end_matches('/'))
        || repeats(agent);
    (!already_said).then(|| title.to_string())
}
