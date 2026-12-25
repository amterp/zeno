use zeno_core::AgentState;
use zeno_core::composition::{DaemonId, WindowName};
use zeno_core::mirror::backend::PaneId;
use zeno_core::pane_filter::{PaneFilter, PaneTest};
use zeno_core::plugin_action::{ActionPaneKind, ActionTab, ActionWindow};

use crate::{PluginActionStrings, PluginActionTab, PluginActionWhen, PluginActionWindow};

impl From<PaneFilter> for PluginActionWhen {
    fn from(filter: PaneFilter) -> Self {
        let mut tests = filter.into_tests().into_iter().map(test_to_wire);
        let first = tests.next().unwrap_or_default();
        Self { alternatives: tests.collect(), ..first }
    }
}

fn test_to_wire(test: PaneTest) -> PluginActionWhen {
    PluginActionWhen {
        kind: test.kind.map(|kind| kind.as_str().to_owned()),
        harness: test.harness.map(|values| PluginActionStrings { values }),
        state: test.state.map(|states| PluginActionStrings {
            values: states.into_iter().map(|state| state.as_str().to_owned()).collect(),
        }),
        floating: test.floating,
        hidden: test.hidden,
        quiet: test.quiet,
        daemon: test.daemon,
        has_decoration: test.has_decoration,
        owned: test.owned,
        directory: test.directory,
        parent: test.parent,
        helper: test.helper,
        tag: test.tag,
        selection: test.selection,
        alternatives: Vec::new(),
    }
}

impl TryFrom<PluginActionWhen> for PaneFilter {
    type Error = ();

    fn try_from(mut when: PluginActionWhen) -> Result<Self, Self::Error> {
        let others = std::mem::take(&mut when.alternatives);
        let tests = std::iter::once(when).chain(others).map(test_from_wire);
        PaneFilter::any_of(tests.collect::<Result<_, _>>()?).ok_or(())
    }
}

fn test_from_wire(when: PluginActionWhen) -> Result<PaneTest, ()> {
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
    Ok(PaneTest {
        kind: when.kind.map(|kind| ActionPaneKind::parse(&kind).ok_or(())).transpose()?,
        harness: when.harness.map(|list| list.values),
        state,
        directory: when.directory,
        owned: when.owned,
        daemon: when.daemon,
        parent: when.parent,
        helper: when.helper,
        floating: when.floating,
        hidden: when.hidden,
        quiet: when.quiet,
        has_decoration: when.has_decoration,
        tag: when.tag,
        selection: when.selection,
    })
}

impl PluginActionWhen {
    /// Whether a reader from before 1.30, which knows fewer of these fields, reads this whole.
    pub fn is_whole_before_filters(&self) -> bool {
        self.owned.is_none()
            && self.directory.is_none()
            && self.parent.is_none()
            && self.helper.is_none()
            && self.tag.is_none()
            && self.selection.is_none()
            && self.alternatives.is_empty()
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
