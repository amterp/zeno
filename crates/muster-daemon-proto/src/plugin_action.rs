use muster_core::AgentState;
use muster_core::composition::{DaemonId, WindowName};
use muster_core::mirror::backend::PaneId;
use muster_core::plugin_action::{ActionPaneKind, ActionTab, ActionWhen, ActionWindow};

use crate::{PluginActionStrings, PluginActionTab, PluginActionWhen, PluginActionWindow};

impl From<ActionWhen> for PluginActionWhen {
    fn from(when: ActionWhen) -> Self {
        Self {
            kind: when.kind.map(|kind| kind.as_str().to_owned()),
            harness: when.harness.map(|values| PluginActionStrings { values }),
            state: when.state.map(|states| PluginActionStrings {
                values: states.into_iter().map(|state| state.as_str().to_owned()).collect(),
            }),
            floating: when.floating,
            hidden: when.hidden,
            quiet: when.quiet,
            daemon: when.daemon,
            has_decoration: when.has_decoration,
        }
    }
}

impl TryFrom<PluginActionWhen> for ActionWhen {
    type Error = ();

    fn try_from(when: PluginActionWhen) -> Result<Self, Self::Error> {
        let kind = when.kind.map(|kind| ActionPaneKind::parse(&kind).ok_or(())).transpose()?;
        let state = when
            .state
            .map(|states| {
                states
                    .values
                    .iter()
                    .map(|word| {
                        AgentState::ALL.into_iter().find(|state| state.as_str() == word).ok_or(())
                    })
                    .collect::<Result<_, _>>()
            })
            .transpose()?;
        Ok(Self {
            kind,
            harness: when.harness.map(|list| list.values),
            state,
            floating: when.floating,
            hidden: when.hidden,
            quiet: when.quiet,
            daemon: when.daemon,
            has_decoration: when.has_decoration,
        })
    }
}

impl From<&ActionTab> for PluginActionTab {
    fn from(tab: &ActionTab) -> Self {
        Self { id: tab.id.to_string(), daemon: tab.daemon.to_string() }
    }
}

impl From<PluginActionTab> for ActionTab {
    fn from(tab: PluginActionTab) -> Self {
        Self { id: tab.id.into(), daemon: DaemonId::new(tab.daemon) }
    }
}

impl From<&ActionWindow> for PluginActionWindow {
    fn from(window: &ActionWindow) -> Self {
        Self {
            id: window.id.to_string(),
            tab: window.tab.as_ref().map(Into::into),
            pane: window.pane.as_ref().map(ToString::to_string),
        }
    }
}

impl From<PluginActionWindow> for ActionWindow {
    fn from(window: PluginActionWindow) -> Self {
        Self {
            id: WindowName::new(window.id),
            tab: window.tab.map(Into::into),
            pane: window.pane.map(PaneId::new),
        }
    }
}
