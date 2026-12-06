//! The pane filter `muster.panes`, `muster.watch_panes` and `muster.again` share
//! (`docs/contracts.md`, section 5.3).

use muster_api::pane::Kind;

use crate::host::{Json, Pane};

const FILTERS: &str = "owned, harness, state, kind, directory, maker and helper";

/// Which panes are meant: every field given must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Filter {
    owned: Option<bool>,
    harness: Option<String>,
    state: Option<String>,
    kind: Option<String>,
    /// The maker's pane id.
    maker: Option<String>,
    /// Whether the pane has a maker.
    helper: Option<bool>,
    /// A directory the pane's is, or is under. `~/` stands for the home of the plugin's machine.
    directory: Option<String>,
}

impl Filter {
    /// Reads a filter a plugin wrote. `what` names the call, for the error.
    pub(crate) fn parse(what: &str, given: &Json) -> Result<Filter, String> {
        let fields = match given {
            Json::Null => return Ok(Filter::default()),
            Json::Object(fields) => fields,
            _ => return Err(format!("{what}: expected a table of filters")),
        };
        let mut filter = Filter::default();
        for (name, value) in fields {
            let text = || match value {
                Json::String(text) => Ok(Some(text.clone())),
                _ => Err(format!("{what}: the filter `{name}` must be a string, and is {value}")),
            };
            let flag = || match value {
                Json::Bool(flag) => Ok(Some(*flag)),
                _ => Err(format!(
                    "{what}: the filter `{name}` must be true or false, and is {value}"
                )),
            };
            match name.as_str() {
                "owned" => filter.owned = flag()?,
                "harness" => filter.harness = text()?,
                "state" => filter.state = text()?,
                "kind" => filter.kind = text()?,
                "maker" => filter.maker = text()?,
                "helper" => filter.helper = flag()?,
                "directory" => filter.directory = text()?,
                other => {
                    return Err(format!(
                        "{what}: `{other}` is not a filter. The filters are {FILTERS}"
                    ));
                }
            }
        }
        Ok(filter)
    }

    /// Whether `pane` is one of the panes meant. `home` is what `~/` in a directory stands for.
    pub(crate) fn matches(&self, pane: &Pane, home: &str) -> bool {
        let is = |wanted: &Option<String>, held: Option<&str>| {
            wanted.as_deref().is_none_or(|wanted| held == Some(wanted))
        };
        let record = &pane.record;
        let kind = record.kind.as_ref().map(|kind| match kind {
            Kind::Terminal(_) => "terminal",
            Kind::Canvas(_) => "canvas",
            Kind::Conversation(_) => "conversation",
        });
        self.owned.is_none_or(|owned| pane.owned == owned)
            && is(&self.harness, record.harness.as_deref())
            && self.state.as_deref().is_none_or(|state| pane.state_word() == state)
            && is(&self.kind, kind)
            && is(&self.maker, record.maker.as_deref())
            && self.helper.is_none_or(|helper| record.maker.is_some() == helper)
            && self.directory.as_deref().is_none_or(|wanted| under(&record.directory, wanted, home))
    }
}

fn under(directory: &str, wanted: &str, home: &str) -> bool {
    let expanded = match wanted.strip_prefix("~/") {
        Some(below_home) => format!("{home}/{below_home}"),
        None => wanted.to_string(),
    };
    let wanted = expanded.strip_suffix('/').unwrap_or(&expanded);
    directory == wanted
        || directory.strip_prefix(wanted).is_some_and(|below| below.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::host::LegacyPane;

    fn pane() -> Pane {
        Pane {
            record: muster_api::Pane {
                pane: "p1".to_string(),
                directory: "/home/test/src/muster".to_string(),
                harness: Some("claude".to_string()),
                state: muster_api::PaneState::Idle.into(),
                maker: Some("p0".to_string()),
                ..muster_api::Pane::default()
            },
            owned: true,
            machine: String::new(),
            legacy: LegacyPane::default(),
        }
    }

    fn matches(filter: &Json) -> bool {
        Filter::parse("muster.panes", filter).expect("a filter").matches(&pane(), "/home/test")
    }

    #[test]
    fn every_field_given_must_match() {
        assert!(matches(&Json::Null));
        assert!(matches(&json!({})));
        assert!(matches(&json!({ "owned": true, "harness": "claude", "state": "idle" })));
        assert!(!matches(&json!({ "owned": true, "harness": "codex" })));
        assert!(!matches(&json!({ "owned": false })));
        assert!(matches(&json!({ "maker": "p0", "helper": true })));
        assert!(!matches(&json!({ "maker": "p9" })));
        assert!(!matches(&json!({ "helper": false })));
        assert!(!matches(&json!({ "kind": "canvas" })));
    }

    #[test]
    fn a_directory_matches_itself_and_what_is_under_it() {
        assert!(matches(&json!({ "directory": "/home/test/src/muster" })));
        assert!(matches(&json!({ "directory": "/home/test/src/" })));
        assert!(matches(&json!({ "directory": "~/src" })));
        assert!(!matches(&json!({ "directory": "/home/test/src/mus" })));
        assert!(!matches(&json!({ "directory": "~/other" })));
    }

    #[test]
    fn an_unknown_filter_names_the_filters() {
        let error = Filter::parse("muster.panes", &json!({ "color": "red" })).unwrap_err();
        assert_eq!(
            error,
            "muster.panes: `color` is not a filter. The filters are owned, harness, state, kind, \
             directory, maker and helper"
        );
        assert!(Filter::parse("muster.panes", &json!({ "owned": "yes" })).is_err());
        assert!(Filter::parse("muster.panes", &json!([1])).is_err());
    }
}
