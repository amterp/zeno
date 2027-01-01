//! Holds a pane filter against a pane as a plugin's handler sees it.

use zeno_api::PaneContent;
use zeno_core::AgentState;
use zeno_core::pane_filter::FilterSubject;
use zeno_core::pane_type::Content;

use crate::host::{Pane, World};

/// A pane in the world a handler sees.
pub(crate) struct Seen<'a> {
    pub(crate) pane: &'a Pane,
    pub(crate) world: &'a World,
}

impl FilterSubject for Seen<'_> {
    fn pane_type(&self) -> Option<&str> {
        Some(self.pane.record.r#type.as_str()).filter(|name| !name.is_empty())
    }

    fn content(&self) -> Option<Content> {
        match self.pane.record.content() {
            PaneContent::Unspecified => None,
            PaneContent::Shell => Some(Content::Shell),
            PaneContent::Rows => Some(Content::Rows),
            PaneContent::Web => Some(Content::Web),
            PaneContent::Conversation => Some(Content::Conversation),
        }
    }

    fn harness(&self) -> Option<&str> {
        self.pane.record.harness.as_deref()
    }

    fn state(&self) -> Option<AgentState> {
        let runs_a_program = self.content().is_none_or(|content| content == Content::Shell);
        runs_a_program.then(|| AgentState::from_backend(&self.pane.state_word()))
    }

    fn directory(&self) -> Option<&str> {
        Some(&self.pane.record.directory)
    }

    fn owned(&self) -> bool {
        self.pane.owned
    }

    fn on_workstation(&self) -> bool {
        match &self.world.workstation {
            None => self.pane.owned,
            Some(machine) => !self.pane.owned && self.pane.machine == *machine,
        }
    }

    fn runs_on(&self, daemon: &str) -> bool {
        self.pane.machine == daemon
            || self.pane.record.source.as_ref().is_some_and(|source| source.daemon == daemon)
    }

    fn parent(&self) -> Option<Option<&str>> {
        Some(self.pane.record.parent.as_deref())
    }

    fn floating(&self) -> Option<bool> {
        Some(self.pane.floating.is_some())
    }

    fn hidden(&self) -> Option<bool> {
        Some(self.pane.record.hidden)
    }

    fn quiet(&self) -> Option<bool> {
        Some(self.pane.record.quiet)
    }

    fn has_decoration(&self, key: &str) -> bool {
        self.pane.record.decorations.iter().any(|held| held.key == key)
    }

    fn selection(&self) -> Option<bool> {
        None
    }

    fn has_tag(&self, name: &str) -> bool {
        self.pane.record.tags.iter().any(|held| held.name == name)
    }

    fn home(&self) -> Option<&str> {
        Some(&self.world.machine.home)
    }
}

#[cfg(test)]
mod tests {
    use conformance::{CaseError, Conformance, fields};
    use serde_json::{Value as Json, json};
    use zeno_core::pane_filter::PaneFilter;

    use super::*;
    use crate::host::Machine;

    /// The same cases a menu answers in zeno-core's tests.
    #[test]
    fn pane_filter_conformance() {
        let corpus = Conformance::load("pane-filter.json");
        let ran = corpus.run(|given| {
            let filter = match PaneFilter::parse_without_window("zeno.panes", &given["filter"]) {
                Ok(filter) => filter,
                Err(refused) => return Ok(fields([("refused", Some(json!(refused)))])),
            };
            let of = given.get("pane").ok_or_else(|| CaseError::new("`pane` is missing"))?;
            let text = |name: &str| of[name].as_str().map(str::to_owned);
            let flag = |name: &str| of[name].as_bool().unwrap_or_default();
            let machine = text("on").unwrap_or_else(|| "local".into());
            let owned = of["owned"].as_bool().unwrap_or(true);
            let state = text("state").unwrap_or_else(|| "unknown".into()).to_uppercase();
            let state = zeno_api::PaneState::from_str_name(&format!("PANE_STATE_{state}"));
            let pane = Pane {
                record: zeno_api::Pane {
                    pane: "p1".into(),
                    directory: text("directory").unwrap_or_default(),
                    harness: text("harness"),
                    state: state.ok_or_else(|| CaseError::new("an unknown `state`"))?.into(),
                    parent: text("parent"),
                    hidden: flag("hidden"),
                    quiet: flag("quiet"),
                    r#type: text("type").unwrap_or_else(|| "terminal".into()),
                    content: match text("content").as_deref() {
                        Some("web") => PaneContent::Web,
                        Some("rows") => PaneContent::Rows,
                        _ => PaneContent::Shell,
                    }
                    .into(),
                    decorations: of["decorations"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|key| zeno_api::PaneDecoration {
                            key: key.as_str().unwrap_or_default().into(),
                            ..zeno_api::PaneDecoration::default()
                        })
                        .collect(),
                    tags: of["tags"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|name| zeno_api::PaneTag {
                            plugin: "shop".into(),
                            name: name.as_str().unwrap_or_default().into(),
                        })
                        .collect(),
                    ..zeno_api::Pane::default()
                },
                owned,
                floating: flag("floating").then_some(crate::workspace::PaneFloat {
                    scope: crate::workspace::FloatScope::Tab,
                    window: None,
                    tab: None,
                    rect: None,
                    minimized: None,
                    order: None,
                }),
                machine: machine.clone(),
            };
            let plugin_is_local = owned == (machine == "local");
            let world = World {
                machine: Machine { home: "/home/test".into(), ..Machine::default() },
                workstation: (!plugin_is_local).then(|| "local".to_string()),
                ..World::default()
            };
            let matches = filter.matches(&Seen { pane: &pane, world: &world });
            Ok(fields([("matches", Some(json!(matches)))]))
        });
        assert_eq!(ran, corpus.cases.len());
        assert!(ran > 0);
        let nothing = PaneFilter::parse("zeno.panes", &Json::Null).unwrap();
        assert_eq!(nothing, PaneFilter::default());
    }
}
