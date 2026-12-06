//! A manifest that `extends` another harness's: written as the keys that differ, and made whole
//! by laying them over the base's before the result is parsed like any other manifest.
//!
//! The merge works on TOML tables rather than compiled manifests, so the resolved manifest is
//! text that [`Manifest::parse`] reads anywhere: a capture carries it, and `muster pane detect`
//! explains with it, without knowing it was ever a variant.
//!
//! - A key the variant sets replaces the base's.
//! - `[[rules]]` and `[[rows]]` are matched by `id`: the variant's entry takes the place of the
//!   base's, and one with a new id goes after the base's entries, so where two rules tie on
//!   priority the base's still comes first.
//! - `[regions]` is matched by name, and `[session]` key by key, since each of its keys says
//!   something of its own. `[server]` is replaced whole: its two keys say one thing.
//! - Identity is the variant's alone: its `id`, `aliases` and `script_paths`, and its `version`,
//!   which say which file this is. Inheriting them would let a variant take the base harness's
//!   panes as its own.

use toml::{Table, Value};

use super::lookup_name;
use crate::manifest::{EXTENDS_ENGINE_VERSION, Manifest};

/// The keys that are never inherited.
const IDENTITY: [&str; 5] = ["id", "aliases", "script_paths", "version", "updated_at"];

/// How long a chain of bases may be: deep enough for a fork of a fork, short enough that a
/// mistake shows as one.
pub(crate) const MAX_CHAIN: usize = 8;

/// A manifest file as written: whole, or a variant of another harness's.
#[derive(Debug, Clone)]
pub enum Written {
    Plain(Box<Manifest>),
    Derived(Derived),
}

/// A manifest that extends another, before its base is found.
#[derive(Debug, Clone)]
pub struct Derived {
    id: String,
    aliases: Vec<String>,
    version: Option<String>,
    base: String,
    table: Table,
}

impl Written {
    /// Reads a manifest's text: parsed and validated when whole, and when it extends another,
    /// only as far as can be known without its base.
    pub fn parse(text: &str) -> Result<Written, String> {
        let table = text.parse::<Table>().map_err(|error| error.to_string())?;
        if !table.contains_key("extends") {
            return Manifest::parse(text).map(|manifest| Written::Plain(Box::new(manifest)));
        }
        Derived::new(table).map(Written::Derived)
    }

    pub fn id(&self) -> &str {
        match self {
            Written::Plain(manifest) => manifest.id(),
            Written::Derived(derived) => &derived.id,
        }
    }

    pub fn aliases(&self) -> &[String] {
        match self {
            Written::Plain(manifest) => manifest.aliases(),
            Written::Derived(derived) => &derived.aliases,
        }
    }

    pub fn version(&self) -> Option<String> {
        match self {
            Written::Plain(manifest) => manifest.version().map(ToString::to_string),
            Written::Derived(derived) => derived.version.clone(),
        }
    }

    /// The id of the harness it extends, when it extends one.
    pub fn extends(&self) -> Option<&str> {
        match self {
            Written::Plain(_) => None,
            Written::Derived(derived) => Some(&derived.base),
        }
    }

    /// The manifest this one is laid over `base`, the text of its base's manifest as some
    /// machine has it in use: for judging a manifest against a machine whose manifests are not
    /// loaded here. A manifest that extends none is its own.
    pub fn resolve_over(&self, base: &str) -> Result<Manifest, String> {
        match self {
            Written::Plain(manifest) => Ok((**manifest).clone()),
            Written::Derived(derived) => derived.resolve(base).map(|(manifest, _)| manifest),
        }
    }
}

impl Derived {
    fn new(mut table: Table) -> Result<Derived, String> {
        let base = match table.remove("extends") {
            Some(Value::String(base)) if !base.trim().is_empty() => base.trim().to_string(),
            _ => return Err("its extends is not the id of a harness".to_string()),
        };
        let engine = table.get("min_engine_version").and_then(Value::as_integer).unwrap_or(0);
        if engine < i64::from(EXTENDS_ENGINE_VERSION) {
            return Err(format!(
                "a manifest that extends another needs min_engine_version \
                 {EXTENDS_ENGINE_VERSION} or newer"
            ));
        }
        let id = match table.get("id") {
            Some(Value::String(id)) => id.clone(),
            _ => return Err("it has no id".to_string()),
        };
        if lookup_name(&base) == lookup_name(&id) {
            return Err(format!(
                "it extends {base}, its own id; a manifest replaces the one with its id, so \
                 write it whole"
            ));
        }
        let aliases = match table.get("aliases") {
            None => Vec::new(),
            Some(Value::Array(aliases)) => aliases
                .iter()
                .map(|alias| alias.as_str().map(str::to_string))
                .collect::<Option<_>>()
                .ok_or("its aliases are not a list of names")?,
            Some(_) => return Err("its aliases are not a list of names".to_string()),
        };
        let version = table.get("version").and_then(Value::as_str).map(str::to_string);
        Ok(Derived { id, aliases, version, base, table })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The id of the harness it extends.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The manifest this one makes over `base`, the text of the base's manifest in use, with
    /// that text: what the loader keeps for it.
    pub(crate) fn resolve(&self, base: &str) -> Result<(Manifest, String), String> {
        let base = base.parse::<Table>().map_err(|error| {
            format!("its base {}'s manifest could not be read again: {error}", self.base)
        })?;
        let text = toml::to_string(&merged(base, self.table.clone())).map_err(|error| {
            format!("it could not be laid over its base {}: {error}", self.base)
        })?;
        let manifest = Manifest::parse(&text)
            .map_err(|error| format!("laid over its base {}, {error}", self.base))?;
        Ok((manifest, text))
    }
}

/// `variant`'s keys laid over `base`'s, as the module says.
fn merged(mut base: Table, variant: Table) -> Table {
    for key in IDENTITY {
        base.remove(key);
    }
    for (key, value) in variant {
        let value = match (key.as_str(), base.remove(&key)) {
            ("min_engine_version", Some(Value::Integer(below))) => match value {
                Value::Integer(own) => Value::Integer(own.max(below)),
                other => other,
            },
            ("rules" | "rows", Some(Value::Array(below))) => match value {
                Value::Array(own) => Value::Array(by_id(below, own)),
                other => other,
            },
            ("regions" | "session", Some(Value::Table(mut below))) => match value {
                Value::Table(own) => {
                    below.extend(own);
                    Value::Table(below)
                }
                other => other,
            },
            (_, _) => value,
        };
        base.insert(key, value);
    }
    base
}

/// `below`'s entries with each of `own`'s in the place of the one with its id, the rest of `own`
/// after them. An entry of `below` with an id `own` already placed is dropped, so a duplicated id
/// is replaced once rather than left behind.
fn by_id(below: Vec<Value>, own: Vec<Value>) -> Vec<Value> {
    let id = |entry: &Value| entry.get("id").and_then(Value::as_str).map(str::to_string);
    let mut own: Vec<Option<Value>> = own.into_iter().map(Some).collect();
    let mut replaced = Vec::new();
    let mut entries = Vec::new();
    for entry in below {
        let Some(name) = id(&entry) else {
            entries.push(entry);
            continue;
        };
        if replaced.contains(&name) {
            continue;
        }
        let at = own.iter().position(|candidate| {
            candidate.as_ref().is_some_and(|candidate| id(candidate).as_ref() == Some(&name))
        });
        match at.and_then(|at| own[at].take()) {
            Some(replacement) => {
                replaced.push(name);
                entries.push(replacement);
            }
            None => entries.push(entry),
        }
    }
    entries.extend(own.into_iter().flatten());
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Table {
        text.parse().unwrap()
    }

    /// A variant judged against a machine whose manifests are not loaded here is laid over the
    /// base's text that machine sent, and keeps its own identity.
    #[test]
    fn a_variant_resolves_over_a_base_s_text() {
        let base = "id = 'base'\nmin_engine_version = 5\n\
                    [[rules]]\nid = 'one'\nstate = 'idle'\ncontains = ['1']\n";
        let variant = Written::parse(
            "id = 'variant'\nextends = 'base'\nmin_engine_version = 23\n\
             [[rules]]\nid = 'two'\nstate = 'blocked'\ncontains = ['2']\n",
        )
        .unwrap();
        let resolved = variant.resolve_over(base).unwrap();
        assert_eq!(resolved.id(), "variant");
        assert!(variant.resolve_over("id = ").unwrap_err().contains("could not be read again"));
        let plain = Written::parse(base).unwrap();
        assert_eq!(plain.resolve_over("ignored").unwrap().id(), "base");
    }

    #[test]
    fn a_variant_replaces_rules_by_id_in_place_and_adds_new_ones_after() {
        let base = table(
            "id = 'base'\naliases = ['b']\nscript_paths = ['pkg/base']\nversion = '1'\n\
             min_engine_version = 21\nown_processes = ['h']\n\
             [[rules]]\nid = 'one'\nstate = 'idle'\ncontains = ['1']\n\
             [[rules]]\nid = 'two'\nstate = 'idle'\ncontains = ['2']\n\
             [[rules]]\nid = 'one'\nstate = 'idle'\ncontains = ['dup']\n\
             [session]\nrename = '/rename {name}'\nclear = '/clear'\n\
             [regions.top]\nrows = 'top'\n",
        );
        let variant = table(
            "id = 'variant'\nmin_engine_version = 23\nown_processes = []\n\
             [[rules]]\nid = 'three'\nstate = 'working'\ncontains = ['3']\n\
             [[rules]]\nid = 'one'\nstate = 'blocked'\ncontains = ['x']\n\
             [session]\nclear = '/new'\n\
             [regions.bottom]\nrows = 'bottom'\n",
        );
        let merged = merged(base, variant);
        let rules: Vec<(&str, &str)> = merged["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| (rule["id"].as_str().unwrap(), rule["state"].as_str().unwrap()))
            .collect();
        assert_eq!(rules, [("one", "blocked"), ("two", "idle"), ("three", "working")]);
        assert_eq!(merged["session"]["rename"].as_str(), Some("/rename {name}"));
        assert_eq!(merged["session"]["clear"].as_str(), Some("/new"));
        assert!(
            merged["regions"].get("top").is_some() && merged["regions"].get("bottom").is_some()
        );
        assert_eq!(merged["own_processes"].as_array().map(Vec::len), Some(0));
        assert_eq!(merged["min_engine_version"].as_integer(), Some(23));
        assert_eq!(merged["id"].as_str(), Some("variant"));
        for key in ["aliases", "script_paths", "version"] {
            assert!(!merged.contains_key(key), "{key} was inherited");
        }
    }

    #[test]
    fn a_variant_is_refused_before_its_base_is_looked_for_when_it_cannot_be_one() {
        let refused = |text: &str| match Written::parse(text) {
            Err(problem) => problem,
            Ok(written) => panic!("{text} read as {written:?}"),
        };
        assert!(refused("id = 'v'\nextends = 'base'\nmin_engine_version = 22\n").contains("23"));
        assert!(refused("id = 'v'\nextends = 'V'\nmin_engine_version = 23\n").contains("own id"));
        assert!(refused("extends = 'base'\nmin_engine_version = 23\n").contains("no id"));
        assert!(refused("id = 'v'\nextends = 3\nmin_engine_version = 23\n").contains("extends"));
        assert!(
            Manifest::parse("id = 'v'\nextends = 'base'\nmin_engine_version = 23\n")
                .unwrap_err()
                .contains("loader")
        );
    }
}
