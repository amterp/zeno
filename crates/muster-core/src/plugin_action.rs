use crate::AgentState;
use crate::composition::DaemonId;
use crate::mirror::backend::TabId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionTab {
    pub id: TabId,
    pub daemon: DaemonId,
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
