//! The types a pane can have (`docs/pane-types.md`, section 3).
//!
//! A type is a named definition that picks a content and may add code to it. The ones Zeno ships
//! for a shell and for a page have no code, and are held here as data, so that a terminal opens
//! whatever the plugins do.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use zeno_core::pane_type::Content;
use zeno_daemon_proto as proto;
use zeno_lua::command::read_params;
use zeno_lua::declaration::Declaration;
use zeno_lua::host::Clock;

use crate::pane_view::Code;

type JsonMap = serde_json::Map<String, Json>;

/// A type's name and where it came from, which tell it apart from a type of the same name that
/// replaces it. The source is a plugin's (`zeno_lua::PluginIdentity::source`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TypeIdentity {
    pub(crate) name: String,
    pub(crate) source: String,
}

impl TypeIdentity {
    pub(crate) fn record(&self) -> proto::PaneType {
        proto::PaneType { name: self.name.clone(), source: self.source.clone() }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PaneType {
    pub(crate) identity: TypeIdentity,
    pub(crate) declaration: Declaration,
    pub(crate) code: Option<Arc<dyn Code>>,
}

impl PaneType {
    fn builtin(content: Content) -> Option<PaneType> {
        let proto::PaneType { name, source } = proto::PaneType::builtin(content)?;
        let identity = TypeIdentity { name, source };
        Some(PaneType { identity, declaration: Declaration::plain(content), code: None })
    }

    /// The arguments a pane of this type is made with, from what a caller gave.
    pub(crate) fn read_args(&self, given: &JsonMap, clock: &dyn Clock) -> Result<JsonMap, String> {
        read_params(&self.identity.name, &self.declaration.args, given, clock)
    }
}

/// Every type this daemon knows.
#[derive(Debug)]
pub(crate) struct Types {
    known: Vec<PaneType>,
}

impl Types {
    /// The types that are there with no plugin loaded.
    pub(crate) fn builtin() -> Types {
        let known = [Content::Shell, Content::Web].into_iter().filter_map(PaneType::builtin);
        let known = known.chain(crate::test_type::wanted()).collect();
        Types { known }
    }

    /// The type of a pane made with none.
    pub(crate) fn unnamed() -> &'static str {
        crate::test_type::unnamed().unwrap_or("terminal")
    }

    pub(crate) fn find(&self, name: &str) -> Option<&PaneType> {
        self.known.iter().find(|known| known.identity.name == name)
    }

    /// The names a pane can be made with, for a refusal to list.
    pub(crate) fn names(&self) -> Vec<&str> {
        self.known.iter().map(|known| known.identity.name.as_str()).collect()
    }

    /// The code to run for a pane that was made with `identity` and holds `content`, or why none
    /// can run. A name that now comes from another source or names another content is another
    /// type, whose code does not know this pane's fields.
    pub(crate) fn code_for(
        &self,
        identity: &TypeIdentity,
        content: Content,
    ) -> Result<Option<Arc<dyn Code>>, String> {
        self.provides(identity, content).map(|known| known.code.clone())
    }

    /// The chords a pane takes for its type: none when its code cannot run for want of its type.
    /// Code that fails keeps them, so that a broken type's key is not typed into the shell.
    pub(crate) fn keys_for(&self, identity: &TypeIdentity, content: Content) -> Vec<String> {
        self.provides(identity, content)
            .map(|known| known.declaration.keys.clone())
            .unwrap_or_default()
    }

    fn provides(&self, identity: &TypeIdentity, content: Content) -> Result<&PaneType, String> {
        let name = &identity.name;
        let Some(known) = self.find(name) else {
            return Err(format!("No plugin provides the pane type {name}."));
        };
        if known.identity.source != identity.source {
            return Err(format!(
                "The pane type {name} now comes from another plugin, and this pane was made with \
                 the one from {}.",
                identity.source
            ));
        }
        if known.declaration.content != content {
            return Err(format!(
                "The pane type {name} now holds {}, and this pane holds {}.",
                known.declaration.content.as_str(),
                content.as_str()
            ));
        }
        Ok(known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types() -> Types {
        let identity = TypeIdentity { name: "files.browser".into(), source: "local".into() };
        let mut types = Types::builtin();
        types.known.push(PaneType {
            identity,
            declaration: Declaration {
                keys: vec!["cmd+j".into()],
                ..Declaration::plain(Content::Rows)
            },
            code: None,
        });
        types
    }

    #[test]
    fn a_shell_and_a_page_have_a_type_with_no_code_and_no_arguments() {
        let types = Types::builtin();
        for (name, content) in [("terminal", Content::Shell), ("canvas", Content::Web)] {
            let known = types.find(name).expect(name);
            assert_eq!(known.identity.source, "builtin");
            assert_eq!(known.declaration, Declaration::plain(content));
            assert!(known.code.is_none());
        }
        assert!(types.find("conversation").is_none(), "nobody can make one by its type");
    }

    #[test]
    fn code_runs_only_for_the_source_and_content_the_pane_was_made_with() {
        let types = types();
        let identity = |name: &str, source: &str| TypeIdentity {
            name: name.to_string(),
            source: source.to_string(),
        };
        let why = |identity: &TypeIdentity, content| types.code_for(identity, content).unwrap_err();
        assert!(types.code_for(&identity("files.browser", "local"), Content::Rows).is_ok());
        assert!(why(&identity("files.gone", "local"), Content::Rows).contains("No plugin"));
        assert!(
            why(&identity("files.browser", "package:a/b"), Content::Rows)
                .contains("another plugin")
        );
        assert!(why(&identity("files.browser", "local"), Content::Shell).contains("holds rows"));

        let keys = |identity: &TypeIdentity, content| types.keys_for(identity, content);
        assert_eq!(keys(&identity("files.browser", "local"), Content::Rows), ["cmd+j"]);
        assert!(keys(&identity("files.gone", "local"), Content::Rows).is_empty());
        assert!(keys(&identity("files.browser", "package:a/b"), Content::Rows).is_empty());
        assert!(keys(&identity("files.browser", "local"), Content::Shell).is_empty());
    }
}
