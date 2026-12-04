//! A harness directory's `adapter.toml`: how to install the adapter the directory holds, as data.
//!
//! Reading one runs nothing. Its commands run only when a person asks for an install, and
//! every file it names is checked to be inside its own directory before the directory is used.

use std::path::{Path, PathBuf};

use crate::install::{Plan, Step, shell_word};

/// The contract this Muster reads. A file written for any other is not loaded.
pub const CONTRACT: i64 = 1;

/// The file's name inside a harness directory.
pub const FILE: &str = "adapter.toml";

/// Where a step or a printed line says the harness directory goes.
const PLACEHOLDER: &str = "{dir}";

/// What an `adapter.toml` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterFile {
    /// What a person calls the harness: "OpenCode".
    pub name: String,
    /// The harness's own commands, run in order, each word as written.
    pub run: Vec<Vec<String>>,
    /// What is left for the person afterwards, a line each.
    pub then: Vec<String>,
}

/// An `adapter.toml` that loaded, with the keys it had that this Muster does not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub adapter: AdapterFile,
    pub unknown_keys: Vec<String>,
}

/// Reads `dir`'s `adapter.toml`: none when it has none, and an error, worded to follow "it is
/// not loaded because", when the file cannot be used.
pub fn read(dir: &Path) -> Result<Option<Read>, String> {
    let path = dir.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("its {FILE} could not be read: {error}")),
    };
    let read = parse(&text).map_err(|problem| format!("its {FILE} {problem}"))?;
    check_paths(dir, &read.adapter).map_err(|problem| format!("its {FILE} {problem}"))?;
    Ok(Some(read))
}

/// The file's text as an adapter, before its paths are checked against a directory.
fn parse(text: &str) -> Result<Read, String> {
    let mut table: toml::Table =
        text.parse().map_err(|error| format!("is not valid TOML: {error}"))?;
    // The contract first: a file for another contract may spell everything after it differently,
    // and saying so is the only useful answer.
    let contract = match table.remove("contract") {
        Some(toml::Value::Integer(contract)) => contract,
        Some(_) => return Err("has a contract that is not a whole number".to_string()),
        None => return Err(format!("names no contract; this Muster reads contract {CONTRACT}")),
    };
    if contract != CONTRACT {
        return Err(format!(
            "is written for contract {contract}, and this Muster reads only contract {CONTRACT}"
        ));
    }
    let name = match table.remove("name") {
        Some(toml::Value::String(name)) if !name.trim().is_empty() => name,
        Some(_) => return Err("has a name that is not a non-empty string".to_string()),
        None => return Err("has no name".to_string()),
    };
    let mut unknown_keys = Vec::new();
    let (mut run, mut then) = (Vec::new(), Vec::new());
    match table.remove("install") {
        None => {}
        Some(toml::Value::Table(mut install)) => {
            if let Some(value) = install.remove("run") {
                run = commands(value)?;
            }
            if let Some(value) = install.remove("then") {
                then = strings(value).ok_or("has an install.then that is not a list of strings")?;
            }
            unknown_keys.extend(install.keys().map(|key| format!("install.{key}")));
        }
        Some(_) => return Err("has an install that is not a table".to_string()),
    }
    unknown_keys.extend(table.keys().cloned());
    unknown_keys.sort();
    Ok(Read { adapter: AdapterFile { name, run, then }, unknown_keys })
}

fn commands(value: toml::Value) -> Result<Vec<Vec<String>>, String> {
    let wrong =
        "has an install.run that is not a list of commands, each a non-empty list of strings";
    let toml::Value::Array(commands) = value else { return Err(wrong.to_string()) };
    commands
        .into_iter()
        .map(|command| strings(command).filter(|words| !words.is_empty()).ok_or(wrong.to_string()))
        .collect()
}

fn strings(value: toml::Value) -> Option<Vec<String>> {
    let toml::Value::Array(values) = value else { return None };
    values
        .into_iter()
        .map(|value| match value {
            toml::Value::String(text) => Some(text),
            _ => None,
        })
        .collect()
}

/// Every path the file names with the placeholder, which must lead, once links are followed, to
/// something inside `dir`.
fn check_paths(dir: &Path, adapter: &AdapterFile) -> Result<(), String> {
    let root = dir.canonicalize().map_err(|error| {
        format!("cannot be checked, since its directory is unreadable: {error}")
    })?;
    for relative in adapter.named_paths()? {
        let path = dir.join(&relative);
        let resolved = path.canonicalize().map_err(|_| {
            format!("names {PLACEHOLDER}/{relative}, which does not exist in its directory")
        })?;
        if !resolved.starts_with(&root) {
            return Err(format!(
                "names {PLACEHOLDER}/{relative}, which resolves to {}, outside its directory",
                resolved.display()
            ));
        }
    }
    Ok(())
}

/// Every path `dir`'s `adapter.toml` names, whether it is there or not: whether the directory
/// loads depends on these as well as on the file itself. None for a file that cannot be read.
pub fn named_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(dir.join(FILE)) else { return Vec::new() };
    let Ok(read) = parse(&text) else { return Vec::new() };
    let paths = read.adapter.named_paths().unwrap_or_default();
    paths.into_iter().map(|relative| dir.join(relative)).collect()
}

/// The path after each placeholder in `text`, up to where `ends_path` says; empty for the
/// directory itself. A placeholder followed by anything but a separator would build a path
/// beside the directory rather than in it, so it is refused.
fn paths_in(text: &str, ends_path: impl Fn(char) -> bool) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(PLACEHOLDER) {
        rest = &rest[at + PLACEHOLDER.len()..];
        match rest.chars().next() {
            None => paths.push(String::new()),
            Some(c) if ends_path(c) => paths.push(String::new()),
            Some('/') => {
                let word = &rest[1..];
                let end = word.find(&ends_path).unwrap_or(word.len());
                paths.push(word[..end].to_string());
                rest = &word[end..];
            }
            Some(_) => {
                return Err(format!(
                    "has {PLACEHOLDER} followed by something other than / in {text:?}; a path \
                     in the directory is written {PLACEHOLDER}/<path>"
                ));
            }
        }
    }
    Ok(paths)
}

impl AdapterFile {
    /// Every path the file names with the placeholder. A command's word reaches the command
    /// whole, with no shell to split it, so its path runs to the end of the word; a printed line
    /// is pasted into a shell, where a quote, `;` or `)` ends a word as surely as a space.
    fn named_paths(&self) -> Result<Vec<String>, String> {
        let mut paths = Vec::new();
        for word in self.run.iter().flatten() {
            paths.extend(paths_in(word, |_| false)?);
        }
        for line in &self.then {
            paths.extend(paths_in(line, |c| c.is_whitespace() || "'\"`;)".contains(c))?);
        }
        Ok(paths)
    }

    /// What installing the adapter in `dir` takes: the placeholder becomes `dir` as it is in a
    /// command's words, and as one shell word in a line printed to be pasted.
    pub fn plan(&self, dir: &Path) -> Plan {
        let raw = dir.display().to_string();
        let quoted = shell_word(&raw);
        Plan {
            commands: self
                .run
                .iter()
                .map(|words| Step {
                    words: words.iter().map(|word| word.replace(PLACEHOLDER, &raw)).collect(),
                    done_if_said: None,
                })
                .collect(),
            then: self.then.iter().map(|line| line.replace(PLACEHOLDER, &quoted)).collect(),
        }
    }
}

/// Every harness directory under `root`, by name so the order is stable: each directory not
/// starting with a dot. Files beside them, a README say, are not harnesses and are passed over.
pub fn directories(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
        })
        .collect();
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory for one test, gone when the test is.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, files: &[(&str, &str)]) -> Scratch {
            let dir =
                std::env::temp_dir().join(format!("muster-adapters-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for (file, text) in files {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const PLUGIN: &str = "contract = 1\nname = \"Sprocket\"\n\n[install]\n\
                          run = [[\"{dir}/install.sh\", \"--into\", \"{dir}\"]]\n\
                          then = [\"  ln -s {dir}/plugin.js ~/plugin.js\"]\n";

    #[test]
    fn a_plan_puts_the_directory_into_each_command_and_quotes_it_in_printed_lines() {
        let scratch = Scratch::new(
            "plan",
            &[("adapter.toml", PLUGIN), ("install.sh", ""), ("plugin.js", "")],
        );
        let read = read(&scratch.0).unwrap().unwrap();
        assert!(read.unknown_keys.is_empty());
        let plan = read.adapter.plan(Path::new("/h/my harnesses/sprocket"));
        assert_eq!(
            plan.commands[0].words,
            ["/h/my harnesses/sprocket/install.sh", "--into", "/h/my harnesses/sprocket"]
        );
        assert_eq!(plan.then, ["  ln -s '/h/my harnesses/sprocket'/plugin.js ~/plugin.js"]);
    }

    #[test]
    fn no_adapter_file_is_no_adapter() {
        let scratch = Scratch::new("none", &[("manifest.toml", "")]);
        assert_eq!(read(&scratch.0), Ok(None));
    }

    #[test]
    fn a_path_leading_out_of_the_directory_is_refused() {
        let escaping = PLUGIN.replace("{dir}/plugin.js", "{dir}/../outside.js");
        let scratch = Scratch::new("escape", &[("adapter.toml", &escaping), ("install.sh", "")]);
        std::fs::write(scratch.0.join("../outside.js"), "").unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(
            refused.contains("{dir}/../outside.js") && refused.contains("outside its directory"),
            "{refused}"
        );
        let _ = std::fs::remove_file(scratch.0.join("../outside.js"));
    }

    #[test]
    fn a_link_leading_out_of_the_directory_is_refused() {
        let scratch = Scratch::new("link", &[("adapter.toml", PLUGIN), ("install.sh", "")]);
        std::os::unix::fs::symlink("/etc/hosts", scratch.0.join("plugin.js")).unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(
            refused.contains("{dir}/plugin.js") && refused.contains("outside its directory"),
            "{refused}"
        );
    }

    #[test]
    fn a_missing_file_or_a_path_beside_the_directory_is_refused() {
        let scratch = Scratch::new("missing", &[("adapter.toml", PLUGIN), ("install.sh", "")]);
        assert!(read(&scratch.0).unwrap_err().contains("does not exist"));
        let beside = PLUGIN.replace("{dir}/plugin.js", "{dir}-old/plugin.js");
        std::fs::write(scratch.0.join("adapter.toml"), beside).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("followed by something other than /"));
    }

    #[test]
    fn a_command_word_s_path_runs_to_the_end_of_the_word() {
        // With no shell between a command and its words, `;` is a filename character there.
        let escaping =
            PLUGIN.replace("\"--into\", \"{dir}\"", "\"{dir}/x;/../../../../etc/hosts\"");
        let scratch = Scratch::new(
            "argv",
            &[("adapter.toml", &escaping), ("install.sh", ""), ("plugin.js", ""), ("x", "")],
        );
        std::fs::create_dir(scratch.0.join("x;")).unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(refused.contains("x;/../../../../etc/hosts"), "{refused}");
    }

    #[test]
    fn the_files_an_adapter_names_are_listed_whether_or_not_they_are_there() {
        let scratch = Scratch::new("named", &[("adapter.toml", PLUGIN), ("install.sh", "")]);
        assert_eq!(
            named_files(&scratch.0),
            [scratch.0.join("install.sh"), scratch.0.join(""), scratch.0.join("plugin.js")]
        );
    }

    #[test]
    fn another_contract_is_not_read() {
        let later = PLUGIN.replace("contract = 1", "contract = 2");
        let scratch = Scratch::new("contract", &[("adapter.toml", &later)]);
        let refused = read(&scratch.0).unwrap_err();
        assert!(refused.contains("contract 2") && refused.contains("only contract 1"), "{refused}");
        std::fs::write(scratch.0.join("adapter.toml"), "name = \"Sprocket\"\n").unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("names no contract"));
    }

    #[test]
    fn unknown_keys_are_named_and_the_rest_is_read() {
        let newer = format!("{PLUGIN}[stale]\ncheck = 1\n")
            .replace("[install]\n", "refresh = []\n[install]\nhelper = \"x\"\n");
        let scratch = Scratch::new(
            "unknown",
            &[("adapter.toml", &newer), ("install.sh", ""), ("plugin.js", "")],
        );
        let read = read(&scratch.0).unwrap().unwrap();
        assert_eq!(read.unknown_keys, ["install.helper", "refresh", "stale"]);
        assert_eq!(read.adapter.name, "Sprocket");
    }

    #[test]
    fn directories_are_listed_by_name_without_files_or_hidden_ones() {
        let scratch = Scratch::new(
            "listing",
            &[("b/manifest.toml", ""), ("a/manifest.toml", ""), (".git/x", ""), ("README.md", "")],
        );
        let names: Vec<_> = directories(&scratch.0)
            .unwrap()
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a", "b"]);
    }
}
