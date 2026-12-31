use crate::AgentState;
use crate::composition::{DaemonId, WindowName};
use crate::mirror::backend::{Pane, PaneId, PaneKind, PluginAction, PluginPaneUse, Tab, TabId};
use crate::pane_filter::{FilterSubject, PaneFilter};

/// What follows the refusal of arguments that a key, a menu or the omni bar ran `action` with.
pub fn run_with_arguments(action: &str) -> String {
    format!("\n\nRun with arguments using `zeno action run {action}`.")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionTab {
    pub id: TabId,
    pub daemon: DaemonId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionWindow {
    pub id: WindowName,
    pub tab: Option<ActionTab>,
    pub pane: Option<PaneId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionMenu {
    Omni,
    Pane,
    AgentRow,
    Tab,
}

impl ActionMenu {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Omni, Self::Pane, Self::AgentRow, Self::Tab]
            .into_iter()
            .find(|item| item.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Omni => "omni",
            Self::Pane => "pane",
            Self::AgentRow => "agent_row",
            Self::Tab => "tab",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionRunOn {
    #[default]
    Pane,
    Workstation,
}

impl ActionRunOn {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Pane, Self::Workstation].into_iter().find(|item| item.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::Workstation => "workstation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionPaneKind {
    Terminal,
    Canvas,
    Conversation,
}

impl ActionPaneKind {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Terminal, Self::Canvas, Self::Conversation]
            .into_iter()
            .find(|item| item.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Canvas => "canvas",
            Self::Conversation => "conversation",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ActionMenuContext<'a> {
    pub daemon: &'a DaemonId,
    pub remote: bool,
    /// Whether that daemon runs the action's plugin too.
    pub owned: bool,
    pub pane: Option<&'a Pane>,
    pub tab: Option<&'a Tab>,
    pub state: Option<AgentState>,
    /// Whether text is selected in the pane.
    pub selection: bool,
}

/// The most selected text an action is given.
pub const MOST_SELECTION_BYTES: usize = 256 * 1024;

/// One run of an action, as a window asks its daemon for it.
#[derive(Clone, Copy, Debug)]
pub struct ActionRun<'a> {
    pub action: &'a str,
    pub args_json: &'a str,
    /// The text selected in the pane, for an action that asks for it.
    pub selection: Option<&'a str>,
    pub caller: crate::intent::ActionCaller,
}

impl PluginAction {
    /// Whether it is given the text selected in its pane.
    pub fn reads_selection(&self) -> bool {
        self.when.as_ref().is_some_and(PaneFilter::asks_for_selection)
    }

    pub fn appears_in(&self, menu: ActionMenu, context: ActionMenuContext<'_>) -> bool {
        self.menus.contains(&menu)
            && (menu != ActionMenu::Tab || self.pane != PluginPaneUse::Required)
            && self.when.as_ref().is_none_or(|when| when.matches(&context))
    }
}

impl FilterSubject for ActionMenuContext<'_> {
    fn kind(&self) -> Option<ActionPaneKind> {
        self.pane.and_then(|pane| ActionPaneKind::of(&pane.kind))
    }

    fn harness(&self) -> Option<&str> {
        self.pane?.agent.as_deref()
    }

    fn state(&self) -> Option<AgentState> {
        self.state
    }

    fn directory(&self) -> Option<&str> {
        self.pane.map(|pane| pane.cwd.as_str())
    }

    fn owned(&self) -> bool {
        self.owned
    }

    fn on_workstation(&self) -> bool {
        !self.remote
    }

    fn runs_on(&self, daemon: &str) -> bool {
        self.daemon.as_str() == daemon
    }

    fn parent(&self) -> Option<Option<&str>> {
        self.pane.map(|pane| pane.parent.as_ref().map(PaneId::as_str))
    }

    fn floating(&self) -> Option<bool> {
        let pane = self.pane?;
        if pane.window_float.is_some() {
            return Some(true);
        }
        self.tab.map(|tab| tab.float(&pane.id).is_some())
    }

    fn hidden(&self) -> Option<bool> {
        self.tab.map(|tab| tab.hidden)
    }

    fn quiet(&self) -> Option<bool> {
        self.pane.map(|pane| pane.quiet)
    }

    fn has_decoration(&self, key: &str) -> bool {
        self.pane.is_some_and(|pane| pane.decorations.iter().any(|held| held.key == key))
    }

    fn selection(&self) -> Option<bool> {
        self.pane.map(|_| self.selection)
    }

    fn has_tag(&self, name: &str) -> bool {
        self.pane.is_some_and(|pane| pane.tags.iter().any(|held| held == name))
    }
}

impl ActionPaneKind {
    fn of<C>(kind: &PaneKind<C>) -> Option<Self> {
        match kind {
            PaneKind::Terminal => Some(Self::Terminal),
            PaneKind::Canvas(_) => Some(Self::Canvas),
            PaneKind::Conversation(_) => Some(Self::Conversation),
            PaneKind::Rows | PaneKind::Unknown => None,
        }
    }
}
