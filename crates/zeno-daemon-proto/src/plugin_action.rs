use zeno_core::AgentState;
use zeno_core::composition::{DaemonId, WindowName};
use zeno_core::mirror::backend::PaneId;
use zeno_core::pane_filter::{PaneFilter, PaneTest};
use zeno_core::pane_type::Content;
use zeno_core::plugin_action::{ActionTab, ActionWindow};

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
        r#type: test.types.map(|values| PluginActionStrings { values }),
        content: test.content.map(|content| content.as_str().to_owned()),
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
        types: when.r#type.map(|list| list.values),
        content: when.content.map(|word| Content::parse(&word).ok_or(())).transpose()?,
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
    /// The first protocol minor whose window reads this whole. An older one knows fewer of its
    /// fields.
    pub fn read_since(&self) -> u32 {
        let own = if self.r#type.is_some() || self.content.is_some() {
            crate::version::PANE_TYPES
        } else if self.owned.is_some()
            || self.directory.is_some()
            || self.parent.is_some()
            || self.helper.is_some()
            || self.tag.is_some()
            || self.selection.is_some()
            || !self.alternatives.is_empty()
        {
            crate::version::PANE_FILTERS
        } else {
            0
        };
        self.alternatives.iter().map(Self::read_since).fold(own, u32::max)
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
