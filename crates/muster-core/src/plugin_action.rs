use crate::AgentState;
use crate::composition::{DaemonId, WindowName};
use crate::mirror::backend::{Pane, PaneId, PaneKind, PluginAction, PluginPaneUse, Tab, TabId};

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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionWhen {
    pub kind: Option<ActionPaneKind>,
    pub harness: Option<Vec<String>>,
    pub state: Option<Vec<AgentState>>,
    pub floating: Option<bool>,
    pub hidden: Option<bool>,
    pub quiet: Option<bool>,
    pub daemon: Option<String>,
    pub has_decoration: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct ActionMenuContext<'a> {
    pub daemon: &'a DaemonId,
    pub remote: bool,
    pub pane: Option<&'a Pane>,
    pub tab: Option<&'a Tab>,
    pub state: Option<AgentState>,
}

impl PluginAction {
    pub fn appears_in(&self, menu: ActionMenu, context: ActionMenuContext<'_>) -> bool {
        self.menus.contains(&menu)
            && (menu != ActionMenu::Tab || self.pane != PluginPaneUse::Required)
            && self.when.as_ref().is_none_or(|when| when.matches(context))
    }
}

impl ActionWhen {
    pub fn matches(&self, context: ActionMenuContext<'_>) -> bool {
        let ActionMenuContext { daemon, remote, pane, tab, state } = context;
        self.daemon.as_deref().is_none_or(|name| match name {
            "local" => !remote,
            "remote" => remote,
            name => daemon.as_str() == name,
        }) && self.hidden.is_none_or(|hidden| tab.is_some_and(|tab| tab.hidden == hidden))
            && self.kind.is_none_or(|kind| pane.is_some_and(|pane| kind.matches(&pane.kind)))
            && self.harness.as_ref().is_none_or(|harnesses| {
                pane.and_then(|pane| pane.agent.as_ref())
                    .is_some_and(|agent| harnesses.contains(agent))
            })
            && self
                .state
                .as_ref()
                .is_none_or(|states| state.is_some_and(|state| states.contains(&state)))
            && self.floating.is_none_or(|floating| {
                pane.zip(tab).is_some_and(|(pane, tab)| tab.float(&pane.id).is_some() == floating)
            })
            && self.quiet.is_none_or(|quiet| pane.is_some_and(|pane| pane.quiet == quiet))
            && self.has_decoration.as_ref().is_none_or(|key| {
                pane.is_some_and(|pane| pane.decorations.iter().any(|it| &it.key == key))
            })
    }
}

impl ActionPaneKind {
    fn matches<C>(self, kind: &PaneKind<C>) -> bool {
        matches!(
            (self, kind),
            (Self::Terminal, PaneKind::Terminal)
                | (Self::Canvas, PaneKind::Canvas(_))
                | (Self::Conversation, PaneKind::Conversation(_))
        )
    }
}
