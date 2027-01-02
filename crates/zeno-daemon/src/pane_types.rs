//! The types a pane can have (`docs/pane-types.md`, section 3).
//!
//! A type is a named definition that picks a content and may add code to it. The ones Zeno ships
//! for a shell and for a page have no code, and are held here as data, so that a terminal opens
//! whatever the plugins do.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::plugins::DEFAULT_MAX_TYPED_PANES;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use zeno_core::pane_type::Content;
use zeno_daemon_proto as proto;
use zeno_lua::command::read_params;
use zeno_lua::declaration::Declaration;
use zeno_lua::host::Clock;
use zeno_lua::runtime::{FirstCommand, PluginType};

use crate::pane_program::{PanePrograms, ProgramCode};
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
    /// The name of the plugin that it is a type of. None for one that is part of Zeno itself.
    pub(crate) fn plugin(&self) -> Option<&str> {
        self.name.split_once('.').map(|(plugin, _)| plugin)
    }

    pub(crate) fn record(&self) -> proto::PaneType {
        proto::PaneType { name: self.name.clone(), source: self.source.clone() }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PaneType {
    pub(crate) identity: TypeIdentity,
    pub(crate) declaration: Declaration,
    pub(crate) code: Option<Arc<dyn Code>>,
    pub(crate) first_command: Option<FirstCommand>,
    /// Why the type cannot run now. Its declaration is then the last that could be read, so that
    /// a mistake saved into its file does not hand its keys to the shell.
    pub(crate) broken: Option<String>,
}

impl PaneType {
    fn builtin(content: Content) -> Option<PaneType> {
        let proto::PaneType { name, source } = proto::PaneType::builtin(content)?;
        let identity = TypeIdentity { name, source };
        Some(PaneType {
            identity,
            declaration: Declaration::plain(content),
            code: None,
            first_command: None,
            broken: None,
        })
    }

    /// The arguments a pane of this type is made with, from what a caller gave.
    pub(crate) fn read_args(&self, given: &JsonMap, clock: &dyn Clock) -> Result<JsonMap, String> {
        read_params(&self.identity.name, &self.declaration.args, given, clock)
    }
}

pub(crate) const STILL_LOADING: &str = "The plugins are still loading. Try again in a moment.";

/// Every type this daemon knows.
#[derive(Debug)]
pub(crate) struct Types {
    /// Those that are there with no plugin.
    own: Vec<PaneType>,
    of_plugins: Vec<PaneType>,
    /// The types that a plugin has a file for and that were never read.
    refused: BTreeMap<String, Unread>,
    /// Whether the plugins have said which types they have. Until then a pane whose type is not
    /// known waits for it and says nothing.
    listed: bool,
    programs: Arc<PanePrograms>,
    /// What runs for each type whose code is a program, by the type's name. It stays the same one
    /// until its plugin is loaded again.
    program_codes: BTreeMap<String, Arc<ProgramCode>>,
    /// How many panes with code may be made on this machine.
    pub(crate) max_panes: usize,
}

#[derive(Debug)]
struct Unread {
    why: String,
    /// Whose file it is, while that plugin runs.
    running_source: Option<String>,
}

/// What a pane's type gives it to run.
pub(crate) type CodeFor = Result<Option<Arc<dyn Code>>, String>;

/// Whether a pane that was given `before` can go on with it now that it would be given `after`.
pub(crate) fn is_same_code(before: &CodeFor, after: &CodeFor) -> bool {
    match (before, after) {
        (Ok(None), Ok(None)) => true,
        (Ok(Some(before)), Ok(Some(after))) => Arc::ptr_eq(before, after),
        (Err(before), Err(after)) => before == after,
        _ => false,
    }
}

impl Types {
    /// The types that are there with no plugin loaded.
    pub(crate) fn new(programs: Arc<PanePrograms>) -> Types {
        let known = [Content::Shell, Content::Web].into_iter().filter_map(PaneType::builtin);
        let own = known.chain(crate::test_type::wanted()).collect();
        Types {
            own,
            of_plugins: Vec::new(),
            refused: BTreeMap::new(),
            listed: false,
            programs,
            program_codes: BTreeMap::new(),
            max_panes: DEFAULT_MAX_TYPED_PANES,
        }
    }

    /// These types with `found` in place of those the plugins had before.
    pub(crate) fn with_plugins(&self, found: Vec<PluginType>) -> Types {
        let mut types = Types {
            own: self.own.clone(),
            of_plugins: Vec::new(),
            refused: BTreeMap::new(),
            listed: true,
            programs: Arc::clone(&self.programs),
            program_codes: BTreeMap::new(),
            max_panes: self.max_panes,
        };
        for found in found {
            let program = self.program_code(&found);
            if let Some(program) = &program {
                types.program_codes.insert(found.name.clone(), Arc::clone(program));
            }
            let PluginType { name, plugin, read, code, first_command, plugin_runs, .. } = found;
            let identity = TypeIdentity { name, source: plugin.source };
            match read {
                Ok(read) => types.of_plugins.push(PaneType {
                    identity,
                    broken: None,
                    declaration: read.declaration,
                    code: code
                        .map(|code| code as Arc<dyn Code>)
                        .or(program.map(|program| program as Arc<dyn Code>)),
                    first_command,
                }),
                Err(why) => {
                    let last = self.find(&identity.name).filter(|last| last.identity == identity);
                    if let Some(last) = last.filter(|_| plugin_runs) {
                        types.of_plugins.push(PaneType {
                            identity,
                            declaration: last.declaration.clone(),
                            code: None,
                            first_command: None,
                            broken: Some(why),
                        });
                    } else {
                        let running_source = plugin_runs.then_some(identity.source);
                        types.refused.insert(identity.name, Unread { why, running_source });
                    }
                }
            }
        }
        types
    }

    /// What runs for a type whose code is a program.
    fn program_code(&self, found: &PluginType) -> Option<Arc<ProgramCode>> {
        let code = ProgramCode::of(found, &self.programs)?;
        let known = self.program_codes.get(&found.name).filter(|known| known.is_same(&code));
        Some(known.map_or_else(|| Arc::new(code), Arc::clone))
    }

    /// Why no pane can be made of the type `name` now, when the plugins say.
    pub(crate) fn refusal(&self, name: &str) -> Option<String> {
        if let Some(known) = self.find(name) {
            return known.broken.clone();
        }
        let refused = self.refused.get(name).map(|unread| unread.why.clone());
        refused.or_else(|| (!self.listed && name.contains('.')).then(|| STILL_LOADING.to_string()))
    }

    /// The type `name`, or why no pane can be made of it now.
    pub(crate) fn usable(&self, name: &str) -> Result<&PaneType, String> {
        if let Some(why) = self.refusal(name) {
            let why = why.trim_end_matches('.');
            return Err(format!("the pane type {name} cannot be used: {why}"));
        }
        self.find(name).ok_or_else(|| {
            format!("there is no pane type {name:?}: this daemon has {}", self.names().join(", "))
        })
    }

    fn known(&self) -> impl Iterator<Item = &PaneType> {
        self.own.iter().chain(&self.of_plugins)
    }

    /// The type of a pane made with none.
    pub(crate) fn unnamed() -> &'static str {
        crate::test_type::unnamed(Content::Shell).unwrap_or("terminal")
    }

    pub(crate) fn find(&self, name: &str) -> Option<&PaneType> {
        self.known().find(|known| known.identity.name == name)
    }

    /// The names a pane can be made with, for a refusal to list.
    pub(crate) fn names(&self) -> Vec<&str> {
        self.known().map(|known| known.identity.name.as_str()).collect()
    }

    /// The code to run for a pane that was made with `identity` and holds `content`, or why none
    /// can run. A name that now comes from another source or names another content is another
    /// type, whose code does not know this pane's fields.
    pub(crate) fn code_for(&self, identity: &TypeIdentity, content: Content) -> CodeFor {
        let Some(known) = self.provides(identity, content)? else { return Ok(None) };
        known.broken.clone().map_or_else(|| Ok(known.code.clone()), Err)
    }

    /// The chords that the app keeps from a pane's program for its type. None where the type draws
    /// rows, which get every key, and none when its code cannot run for want of its type.
    /// Code that fails keeps them, so that a broken type's key is not typed into the shell. Nothing
    /// while the plugins have not said yet which types they have.
    fn keys_for(&self, identity: &TypeIdentity, content: Content) -> Option<Vec<String>> {
        self.declared(identity, content, |declaration| match content {
            Content::Rows => Vec::new(),
            _ => declaration.keys.clone(),
        })
    }

    /// The chords that a type which draws rows finds in the keys it gets. None as in
    /// [`Types::keys_for`].
    fn keys_in_rows_for(&self, identity: &TypeIdentity, content: Content) -> Option<Vec<String>> {
        self.declared(identity, content, |declaration| match content {
            Content::Rows => declaration.keys.clone(),
            _ => Vec::new(),
        })
    }

    /// Whether files dropped on the pane are for its type, whose code may have stopped. None where
    /// nobody can say, as in [`Types::keys_for`].
    fn takes_drops(&self, identity: &TypeIdentity, content: Content) -> Option<bool> {
        self.declared(identity, content, |declaration| declaration.takes_drops)
    }

    fn declared<T: Default>(
        &self,
        identity: &TypeIdentity,
        content: Content,
        read: impl FnOnce(&Declaration) -> T,
    ) -> Option<T> {
        let is_unread = |unread: &Unread| unread.running_source.as_ref() == Some(&identity.source);
        match self.provides(identity, content) {
            Ok(known) => known.map(|known| read(&known.declaration)),
            // A daemon that took the pane over never read the type, and the last one did.
            Err(_) if self.refused.get(&identity.name).is_some_and(is_unread) => None,
            Err(_) => Some(T::default()),
        }
    }

    /// Whether the plugins have still to say if they have this type.
    pub(crate) fn awaits(&self, identity: &TypeIdentity) -> bool {
        let name = &identity.name;
        !self.listed && self.find(name).is_none() && !self.refused.contains_key(name)
    }

    /// Writes in `record` what its type takes and whether its code can be restarted, and says
    /// whether that changed. Until the plugins have said which types they have, a pane keeps
    /// what the daemon before this one handed over with it.
    pub(crate) fn describe(&self, record: &mut proto::Pane) -> bool {
        let Some((named, content)) = record.r#type.clone().zip(record.content()) else {
            return false;
        };
        let identity = TypeIdentity { name: named.name, source: named.source };
        if self.awaits(&identity) {
            return false;
        }
        let keys = self.keys_for(&identity, content).unwrap_or_else(|| record.type_keys.clone());
        let keys_in_rows = self
            .keys_in_rows_for(&identity, content)
            .unwrap_or_else(|| record.type_keys_in_rows.clone());
        let restarts = matches!(self.code_for(&identity, content), Ok(Some(_)));
        let takes_drops = self.takes_drops(&identity, content).unwrap_or(record.takes_drops);
        let changed = record.type_keys != keys
            || record.type_keys_in_rows != keys_in_rows
            || record.type_restarts != restarts
            || record.takes_drops != takes_drops;
        record.type_keys = keys;
        record.type_keys_in_rows = keys_in_rows;
        record.takes_drops = takes_drops;
        record.type_restarts = restarts;
        changed
    }

    /// None while the plugins have not said yet which types they have.
    fn provides(
        &self,
        identity: &TypeIdentity,
        content: Content,
    ) -> Result<Option<&PaneType>, String> {
        let name = &identity.name;
        let Some(known) = self.find(name) else {
            return match self.refused.get(name) {
                Some(unread) => Err(unread.why.clone()),
                None if self.listed => Err(format!("No plugin provides the pane type {name}.")),
                None => Ok(None),
            };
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
        Ok(Some(known))
    }
}

#[cfg(test)]
mod tests {
    use zeno_lua::host::{PluginId, PluginIdentity};
    use zeno_lua::pane_type::TypeRead;

    use super::*;

    fn builtin() -> Types {
        Types::new(PanePrograms::new(std::sync::Weak::new()))
    }

    fn types() -> Types {
        let with_a_key = |name: &str, content| PaneType {
            identity: TypeIdentity { name: name.into(), source: "local".into() },
            declaration: Declaration { keys: vec!["cmd+j".into()], ..Declaration::plain(content) },
            code: None,
            first_command: None,
            broken: None,
        };
        let mut types = Types { listed: true, ..builtin() };
        types.of_plugins.push(with_a_key("files.browser", Content::Rows));
        types.of_plugins.push(with_a_key("notes.pad", Content::Shell));
        types
    }

    #[test]
    fn a_type_that_was_never_read_leaves_a_pane_the_keys_it_came_with() {
        let identity =
            |source: &str| TypeIdentity { name: "files.browser".into(), source: source.into() };
        let broken = |plugin_runs| {
            builtin().with_plugins(vec![found("files.browser", Err("typo"), plugin_runs)])
        };
        let keys = |types: &Types, source| types.keys_for(&identity(source), Content::Shell);
        assert_eq!(keys(&broken(true), "local"), None);
        assert_eq!(keys(&broken(true), "package:a/b"), Some(Vec::new()), "another plugin's");
        assert_eq!(keys(&broken(false), "local"), Some(Vec::new()), "it is turned off");
    }

    #[test]
    fn a_pane_whose_type_cannot_be_read_keeps_its_keys_and_has_no_code_to_restart() {
        let handed_over = proto::Pane {
            kind: Some(proto::pane::Kind::Terminal(proto::Terminal::default())),
            r#type: Some(proto::PaneType { name: "files.browser".into(), source: "local".into() }),
            type_keys: vec!["cmd+j".into()],
            type_restarts: true,
            ..proto::Pane::default()
        };
        let mut record = handed_over.clone();
        assert!(!builtin().describe(&mut record), "the plugins are still loading");
        assert_eq!(record, handed_over);

        let broken = vec![found("files.browser", Err("typo"), true)];
        assert!(builtin().with_plugins(broken).describe(&mut record));
        assert_eq!(record, proto::Pane { type_restarts: false, ..handed_over });
    }

    #[test]
    fn a_shell_and_a_page_have_a_type_with_no_code_and_no_arguments() {
        let types = builtin();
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

        let keys = |identity: &TypeIdentity, content| types.keys_for(identity, content).unwrap();
        assert!(
            keys(&identity("files.browser", "local"), Content::Rows).is_empty(),
            "every key goes to its rows, and a text there may take one that the type declares"
        );
        let in_rows = |name, content| types.keys_in_rows_for(&identity(name, "local"), content);
        assert_eq!(in_rows("files.browser", Content::Rows).unwrap(), ["cmd+j"]);
        assert!(in_rows("notes.pad", Content::Shell).unwrap().is_empty());
        assert_eq!(keys(&identity("notes.pad", "local"), Content::Shell), ["cmd+j"]);
        assert!(keys(&identity("files.gone", "local"), Content::Rows).is_empty());
        assert!(keys(&identity("files.browser", "package:a/b"), Content::Rows).is_empty());
        assert!(keys(&identity("files.browser", "local"), Content::Shell).is_empty());
        let unlisted = builtin();
        assert_eq!(unlisted.keys_for(&identity("files.browser", "local"), Content::Rows), None);
    }

    fn found(name: &str, read: Result<Declaration, &str>, plugin_runs: bool) -> PluginType {
        PluginType {
            name: name.to_string(),
            plugin: PluginIdentity {
                name: PluginId::new("files").unwrap(),
                source: "local".to_string(),
            },
            read: read
                .map(|declaration| TypeRead {
                    declaration,
                    runs_code: true,
                    run: None,
                    program: None,
                })
                .map_err(str::to_string),
            code: None,
            first_command: None,
            plugin_runs,
            directory: None,
        }
    }

    #[test]
    fn a_pane_says_nothing_of_a_missing_type_until_the_plugins_have_said_theirs() {
        let gone = TypeIdentity { name: "files.gone".into(), source: "local".into() };
        let types = builtin();
        assert!(matches!(types.code_for(&gone, Content::Shell), Ok(None)));
        assert!(types.refusal("files.gone").unwrap().contains("still loading"));
        let types = types.with_plugins(Vec::new());
        assert!(types.code_for(&gone, Content::Shell).unwrap_err().contains("No plugin"));
        assert_eq!(types.refusal("files.gone"), None);
        assert!(types.find("terminal").is_some());
    }

    #[test]
    fn a_type_with_a_mistake_in_its_file_keeps_what_it_declared_while_its_plugin_runs() {
        let keys = Declaration { keys: vec!["cmd+j".into()], ..Declaration::plain(Content::Shell) };
        let identity = TypeIdentity { name: "files.shell".into(), source: "local".into() };
        let good = builtin().with_plugins(vec![found("files.shell", Ok(keys), true)]);
        let why = "panes/shell.lua:3: unexpected symbol";
        let broken = good.with_plugins(vec![found("files.shell", Err(why), true)]);
        assert_eq!(broken.find("files.shell").unwrap().declaration.keys, ["cmd+j"]);
        assert_eq!(broken.code_for(&identity, Content::Shell).unwrap_err(), why);
        assert_eq!(broken.refusal("files.shell").unwrap(), why);
        let still = broken.with_plugins(vec![found("files.shell", Err(why), true)]);
        assert_eq!(still.find("files.shell").unwrap().declaration.keys, ["cmd+j"]);

        let off = "The plugin `files` does not run.";
        let off_now = good.with_plugins(vec![found("files.shell", Err(off), false)]);
        assert!(off_now.find("files.shell").is_none(), "its keys are the shell's again");
        assert_eq!(off_now.code_for(&identity, Content::Shell).unwrap_err(), off);
    }
}
