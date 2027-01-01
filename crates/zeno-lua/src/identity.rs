//! Which plugin a store, an operation or a banner belongs to (`docs/contracts.md`, section 5.1).

use zeno_verbs::asked::Caller;

use crate::host::PluginId;

/// A plugin's name and where it came from, which tell it apart from a plugin of the same name
/// that it replaces.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PluginIdentity {
    pub name: PluginId,
    /// `builtin`, `local`, `user`, or `package:` and the package's repository. Empty when only
    /// the name is known, as it is for anything kept before Zeno recorded where a plugin came
    /// from.
    pub source: String,
}

impl PluginIdentity {
    #[doc(hidden)]
    pub fn for_test() -> PluginIdentity {
        PluginIdentity::named(PluginId::new("test").expect("a plugin's name"))
    }

    /// A plugin known by its name alone.
    pub fn named(name: PluginId) -> PluginIdentity {
        PluginIdentity { name, source: String::new() }
    }

    /// Whether something addressed to this plugin is for `running`. What is addressed to a name
    /// alone is for whichever copy of it runs.
    pub fn is_for(&self, running: &PluginIdentity) -> bool {
        self.name == running.name && (self.source.is_empty() || self.source == running.source)
    }

    /// Who this plugin is to the daemon it calls verbs on.
    pub fn caller(&self) -> Caller {
        Caller::Plugin { name: self.name.to_string(), source: self.source.clone() }
    }

    /// The plugin a verb's caller is, when it is one.
    pub fn of_caller(caller: &Caller) -> Option<PluginIdentity> {
        let Caller::Plugin { name, source } = caller else { return None };
        Some(PluginIdentity { name: PluginId::new(name).ok()?, source: source.clone() })
    }
}
