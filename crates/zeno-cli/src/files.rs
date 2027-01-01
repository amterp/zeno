//! A file named on the command line, as the value that names its machine
//! (`docs/pane-types.md`, section 11).

use std::path::Path;

use serde_json::{Map, Value};
use zeno_api as api;
use zeno_core::file_ref::{FileRef, normalized};

/// The machine and the path in `MACHINE:/path`. Anything else is a path on this machine, and so is
/// one that begins with `./`, whatever follows.
pub(crate) fn remote_path(operand: &str) -> Option<(&str, &str)> {
    let (machine, path) = operand.split_once(':')?;
    (!machine.is_empty() && !machine.contains('/') && path.starts_with('/'))
        .then_some((machine, path))
}

/// Where a command is typed, which is what its files are named from.
pub(crate) struct Near<'a> {
    pub(crate) directory: Option<&'a Path>,
    pub(crate) home: Option<&'a Path>,
    /// The machine of the daemon that was asked.
    pub(crate) machine: &'a api::Machine,
    /// What that daemon knows of the machines attached to it.
    pub(crate) attached: &'a api::Snapshot,
}

/// Turns each word given for a `file` into the file it names, and leaves every other argument as it
/// was typed.
pub(crate) fn read(
    given: &mut Map<String, Value>,
    declared: &[api::TypeParam],
    near: &Near<'_>,
) -> Result<(), String> {
    for param in declared.iter().filter(|param| param.r#type == "file") {
        match given.get_mut(&param.name) {
            Some(Value::Array(words)) => {
                for word in words {
                    near.replace(word)?;
                }
            }
            Some(word) => near.replace(word)?,
            None => {}
        }
    }
    Ok(())
}

impl Near<'_> {
    fn replace(&self, word: &mut Value) -> Result<(), String> {
        if let Value::String(operand) = word {
            *word = serde_json::to_value(self.file(operand)?).map_err(|why| why.to_string())?;
        }
        Ok(())
    }

    fn file(&self, operand: &str) -> Result<FileRef, String> {
        let (machine, path) = match remote_path(operand) {
            Some((name, path)) => (self.named(name, operand)?, path.to_string()),
            None => (self.machine, self.local(operand)?),
        };
        let daemon = machine.source.as_ref().map(|source| source.daemon.clone());
        Ok(FileRef {
            daemon: daemon.unwrap_or_default(),
            machine: machine.name.clone(),
            path: normalized(&path),
            ..FileRef::default()
        })
    }

    /// The attached machine of that name. One that was rebuilt is known twice, and the one that is
    /// connected is meant.
    fn named(&self, name: &str, operand: &str) -> Result<&api::Machine, String> {
        let is_current = |machine: &api::Machine| {
            self.attached.sources.iter().any(|status| {
                status.source == machine.source && status.state() == api::SourceState::Current
            })
        };
        let machines = self.attached.machines.iter().chain([self.machine]);
        machines
            .filter(|machine| machine.name == name)
            .max_by_key(|found| is_current(found))
            .ok_or_else(|| {
                format!("no machine called {name} is attached; write ./{operand} for a file here")
            })
    }

    fn local(&self, operand: &str) -> Result<String, String> {
        // A shell leaves the ~ of `root=~/src` as it is, since it does not begin the word.
        let from_home =
            operand.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/'));
        let path = match (from_home, self.home) {
            (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
            _ if Path::new(operand).is_absolute() => operand.into(),
            _ => self.directory.ok_or("the current directory is unavailable")?.join(operand),
        };
        path.into_os_string().into_string().map_err(|path| {
            format!("a file's path has to be UTF-8: {}", path.to_string_lossy().escape_debug())
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn machine(name: &str, daemon: &str) -> api::Machine {
        let source = Some(api::Source { daemon: daemon.into(), instance: 1 });
        api::Machine { name: name.into(), source, ..api::Machine::default() }
    }

    fn named(operand: &str) -> Result<(String, String, String), String> {
        let (laptop, rebuilt) = (machine("laptop", "d1"), machine("devenv", "d3"));
        let attached = api::Snapshot {
            sources: vec![api::SourceStatus {
                source: rebuilt.source.clone(),
                state: api::SourceState::Current.into(),
                unreachable_since_ms: None,
            }],
            machines: vec![laptop.clone(), rebuilt, machine("devenv", "d2")],
            ..api::Snapshot::default()
        };
        let near = Near {
            directory: Some(Path::new("/work/repo")),
            home: Some(Path::new("/home/me")),
            machine: &laptop,
            attached: &attached,
        };
        near.file(operand).map(|file| (file.daemon, file.machine, file.path))
    }

    #[test]
    fn a_path_is_on_the_machine_it_is_typed_on_unless_it_names_another() {
        for (operand, daemon, path) in [
            (".", "d1", "/work/repo"),
            ("src/../a b", "d1", "/work/repo/a b"),
            ("/tmp//x/", "d1", "/tmp/x"),
            ("~", "d1", "/home/me"),
            ("~/x", "d1", "/home/me/x"),
            ("~x", "d1", "/work/repo/~x"),
            ("laptop:/tmp/x", "d1", "/tmp/x"),
            ("devenv:/tmp/../x", "d3", "/x"),
            ("./devenv:/x", "d1", "/work/repo/devenv:/x"),
            ("devenv:x", "d1", "/work/repo/devenv:x"),
        ] {
            let machine = if daemon == "d1" { "laptop" } else { "devenv" };
            assert_eq!(
                named(operand),
                Ok((daemon.into(), machine.into(), path.into())),
                "{operand}"
            );
        }
        let why = named("winbox:/x").unwrap_err();
        assert_eq!(why, "no machine called winbox is attached; write ./winbox:/x for a file here");
    }

    #[test]
    fn only_what_is_declared_as_a_file_is_read_as_one() {
        let declared = |name: &str, kind: &str| api::TypeParam {
            name: name.into(),
            r#type: kind.into(),
            ..api::TypeParam::default()
        };
        let laptop = machine("laptop", "d1");
        let near = Near {
            directory: Some(Path::new("/work")),
            home: None,
            machine: &laptop,
            attached: &api::Snapshot::default(),
        };
        let mut given = json!({ "text": "a", "files": ["a", "b"], "other": "a" });
        let given = given.as_object_mut().unwrap();
        read(given, &[declared("text", "string"), declared("files", "file")], &near).unwrap();
        let file = |path: &str| json!({ "daemon": "d1", "machine": "laptop", "path": path });
        let read =
            json!({ "text": "a", "files": [file("/work/a"), file("/work/b")], "other": "a" });
        assert_eq!(Value::Object(given.clone()), read);
    }

    #[test]
    fn one_remote_operand_names_a_configured_machine_and_an_absolute_path() {
        assert_eq!(remote_path("devenv:/tmp/team:report"), Some(("devenv", "/tmp/team:report")));
        assert_eq!(remote_path("./devenv:/tmp/team:report"), None);
        assert_eq!(remote_path("/tmp/local:report"), None);
        assert_eq!(remote_path("devenv:relative"), None);
    }
}
