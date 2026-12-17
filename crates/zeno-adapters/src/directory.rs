//! A harness directory's `adapter.toml`: how to install the adapter the directory holds, as data.
//!
//! Reading one runs nothing. Its commands run only when a person asks for an install, and
//! every file it names is checked to be inside its own directory before the directory is used.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::install::{Plan, Step, shell_word};
use crate::wake_socket::{self, WakeSocketSpec};

/// How long a helper may run before Zeno stops it and everything it started.
pub const INSTALL_HELPER_LIMIT: Duration = Duration::from_mins(5);
pub const DIFFERS_LIMIT: Duration = Duration::from_secs(10);
pub const REFRESH_LIMIT: Duration = Duration::from_mins(1);

/// What a `differs` helper's exit status says of the harness's copy of the adapter. Not 1 for
/// differs: an uncaught Python exception and a `set -e` script exit 1, and a crash must not read
/// as an answer.
pub const COPY_MATCHES: i32 = 0;
pub const COPY_DIFFERS: i32 = 10;
/// From `differs` and `refresh` alike: the harness has no copy of the adapter.
pub const NOT_INSTALLED: i32 = 3;
/// From `refresh`: the helper chose not to touch the copy, and its output says why.
pub const LEFT_ALONE: i32 = 4;

/// The contract this Zeno reads. A file written for any other is not loaded.
pub const CONTRACT: i64 = 1;

/// The file's name inside a harness directory.
pub const FILE: &str = "adapter.toml";

/// Where a step or a printed line says the harness directory goes.
const PLACEHOLDER: &str = "{dir}";
/// Where a printed line says the directory goes inside a JSON string, as a settings snippet a
/// person pastes does: the shell word `{dir}` would be, escaped for JSON, so that the string's
/// value is still a command a shell reads the directory back from.
const JSON_PLACEHOLDER: &str = "{dir:json}";

/// What an `adapter.toml` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterFile {
    /// What a person calls the harness: "OpenCode".
    pub name: String,
    /// Whether this adapter reports agent state to Zeno. Only an adapter that declares
    /// `reports = true` can be flagged as "(adapter not reporting)".
    pub reports: bool,
    /// The harness's own commands, run in order, each word as written.
    pub run: Vec<Vec<String>>,
    /// What is left for the person afterwards, a line each.
    pub then: Vec<String>,
    /// What to tell the person when installing fails, after Zeno's own account of it.
    pub on_failure: Option<String>,
    /// The executables the directory ships for what a list of commands cannot say, each a path
    /// inside the directory.
    pub helpers: Helpers,
    /// The session's wake socket, for a harness that has one.
    pub wake_socket: Option<WakeSocketSpec>,
    /// A variable the harness gives the processes it starts.
    pub process_marker_environment: Option<String>,
}

/// A harness directory's helpers, each the path of an executable relative to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Helpers {
    pub install: Option<String>,
    pub differs: Option<String>,
    pub refresh: Option<String>,
}

/// One of the helpers a harness directory may ship, by what Zeno runs it for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    /// Installs the adapter, in place of `install.run`.
    Install,
    /// Says whether the copy the harness keeps of the adapter differs from the directory's.
    Differs,
    /// Brings that copy up to date, keeping whatever the person set on it.
    Refresh,
}

impl Helper {
    /// The key that names it in `[helpers]`.
    pub fn key(self) -> &'static str {
        match self {
            Helper::Install => "install",
            Helper::Differs => "differs",
            Helper::Refresh => "refresh",
        }
    }
}

impl Helpers {
    pub fn get(&self, helper: Helper) -> Option<&str> {
        match helper {
            Helper::Install => self.install.as_deref(),
            Helper::Differs => self.differs.as_deref(),
            Helper::Refresh => self.refresh.as_deref(),
        }
    }

    fn named(&self) -> impl Iterator<Item = (Helper, &str)> {
        [Helper::Install, Helper::Differs, Helper::Refresh]
            .into_iter()
            .filter_map(|helper| Some((helper, self.get(helper)?)))
    }
}

/// An `adapter.toml` that loaded, with the keys it had that this Zeno does not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub adapter: AdapterFile,
    pub unknown_keys: Vec<String>,
}

/// The most a harness file the loader reads may hold. Manifests and adapter files run to a few
/// kilobytes; the daemon reads every one every couple of seconds, so a file this large is a
/// mistake that would cost it memory and time on each read.
pub const LARGEST_FILE_BYTES: u64 = 1024 * 1024;

/// The text of the file at `path`, refusing anything but a regular file once links are
/// followed, and anything over [`LARGEST_FILE_BYTES`]. A named pipe or a device would otherwise
/// hold the loader, which the daemon runs every couple of seconds, until something wrote to it:
/// the file is opened without waiting for a writer and checked before it is read.
pub fn read_regular(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "it is not a regular file",
        ));
    }
    let too_large = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("it is larger than {} MiB", LARGEST_FILE_BYTES / (1024 * 1024)),
        )
    };
    if metadata.len() > LARGEST_FILE_BYTES {
        return Err(too_large());
    }
    // A file still being written can grow past the size it had when it was checked.
    let mut text = String::new();
    file.take(LARGEST_FILE_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LARGEST_FILE_BYTES {
        return Err(too_large());
    }
    Ok(text)
}

/// Reads `dir`'s `adapter.toml`: none when it has none, and an error, worded to follow "it is
/// not loaded because", when the file cannot be used.
pub fn read(dir: &Path) -> Result<Option<Read>, String> {
    let path = dir.join(FILE);
    let text = match read_regular(&path) {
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
        None => return Err(format!("names no contract; this Zeno reads contract {CONTRACT}")),
    };
    if contract != CONTRACT {
        return Err(format!(
            "is written for contract {contract}, and this Zeno reads only contract {CONTRACT}"
        ));
    }
    let name = match table.remove("name") {
        Some(toml::Value::String(name)) if !name.trim().is_empty() => name,
        Some(_) => return Err("has a name that is not a non-empty string".to_string()),
        None => return Err("has no name".to_string()),
    };
    let reports = match table.remove("reports") {
        None => false,
        Some(toml::Value::Boolean(reports)) => reports,
        Some(_) => return Err("has a reports that is not true or false".to_string()),
    };
    let process_marker_environment = process_marker(table.remove("process_marker_environment"))?;
    let mut unknown_keys = Vec::new();
    let (mut run, mut then, mut on_failure) = (Vec::new(), Vec::new(), None);
    match table.remove("install") {
        None => {}
        Some(toml::Value::Table(mut install)) => {
            if let Some(value) = install.remove("run") {
                run = commands(value)?;
            }
            if let Some(value) = install.remove("then") {
                then = strings(value).ok_or("has an install.then that is not a list of strings")?;
            }
            match install.remove("on_failure") {
                None => {}
                Some(toml::Value::String(line)) => on_failure = Some(line),
                Some(_) => return Err("has an install.on_failure that is not a string".to_string()),
            }
            unknown_keys.extend(install.keys().map(|key| format!("install.{key}")));
        }
        Some(_) => return Err("has an install that is not a table".to_string()),
    }
    let mut helpers = Helpers::default();
    match table.remove("helpers") {
        None => {}
        Some(toml::Value::Table(mut named)) => {
            for helper in [Helper::Install, Helper::Differs, Helper::Refresh] {
                let Some(value) = named.remove(helper.key()) else { continue };
                let path = helper_path(helper, value)?;
                match helper {
                    Helper::Install => helpers.install = Some(path),
                    Helper::Differs => helpers.differs = Some(path),
                    Helper::Refresh => helpers.refresh = Some(path),
                }
            }
            unknown_keys.extend(named.keys().map(|key| format!("helpers.{key}")));
        }
        Some(_) => return Err("has a helpers that is not a table".to_string()),
    }
    if helpers.install.is_some() && !run.is_empty() {
        return Err("has both install.run and helpers.install; an adapter installs one way, so \
                    keep one"
            .to_string());
    }
    if helpers.refresh.is_some() != helpers.differs.is_some() {
        return Err("has only one of helpers.differs and helpers.refresh; Zeno asks whether the \
                    copy differs before a refresh and checks it no longer does after, and a copy \
                    said to differ needs a refresh to bring it up to date"
            .to_string());
    }
    // Refused rather than read under its old name, so an adapter written for 0.31.0 says what to
    // change instead of loading without its wakes.
    if table.contains_key("inbox") {
        return Err(
            "has an [inbox] table, which is now called [wake_socket]: rename it".to_string()
        );
    }
    let wake_socket = match table.remove("wake_socket") {
        None => None,
        Some(toml::Value::Table(declared)) => Some(wake_socket_in(declared, &mut unknown_keys)?),
        Some(_) => return Err("has a wake socket that is not a table".to_string()),
    };
    unknown_keys.extend(table.keys().cloned());
    unknown_keys.sort();
    Ok(Read {
        adapter: AdapterFile {
            name,
            reports,
            run,
            then,
            on_failure,
            helpers,
            wake_socket,
            process_marker_environment,
        },
        unknown_keys,
    })
}

fn process_marker(value: Option<toml::Value>) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(toml::Value::String(name)) if !name.is_empty() && !name.contains(['=', '\0']) => {
            Ok(Some(name))
        }
        Some(_) => Err("needs a variable name for process_marker_environment".to_string()),
    }
}

/// A helper's path inside the directory, from a value written `{dir}/<path>`: a helper is always
/// one of the directory's own files.
fn helper_path(helper: Helper, value: toml::Value) -> Result<String, String> {
    let key = helper.key();
    let toml::Value::String(text) = value else {
        return Err(format!("has a helpers.{key} that is not a string"));
    };
    match text.strip_prefix(PLACEHOLDER).and_then(|rest| rest.strip_prefix('/')) {
        Some(path) if !path.is_empty() && !path.contains(PLACEHOLDER) => Ok(path.to_string()),
        _ => Err(format!(
            "has helpers.{key} = {text:?}; a helper is a file in the directory, written \
             {PLACEHOLDER}/<path>"
        )),
    }
}

/// `[wake_socket]`: which transport, the variable a session's socket is in, and what a wake is.
fn wake_socket_in(
    mut declared: toml::Table,
    unknown_keys: &mut Vec<String>,
) -> Result<WakeSocketSpec, String> {
    let mut text = |key: &str| match declared.remove(key) {
        Some(toml::Value::String(value)) => Ok(value),
        Some(_) => Err(format!("has a wake_socket.{key} that is not a string")),
        None => Err(format!("has a wake socket with no {key}")),
    };
    let transport = text("transport")?;
    if transport != wake_socket::TRANSPORT {
        return Err(format!(
            "has a wake socket whose transport is {transport:?}, and this Zeno knows only {:?}",
            wake_socket::TRANSPORT
        ));
    }
    let (environment, wake) = (text("environment")?, text("wake")?);
    let spec = WakeSocketSpec::new(environment, wake)
        .map_err(|problem| format!("has a wake socket whose {problem}"))?;
    unknown_keys.extend(declared.keys().map(|key| format!("wake_socket.{key}")));
    Ok(spec)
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
    for (helper, relative) in adapter.helpers.named() {
        let key = helper.key();
        let metadata = std::fs::metadata(dir.join(relative)).map_err(|error| {
            format!("names helpers.{key} {PLACEHOLDER}/{relative}, which cannot be read: {error}")
        })?;
        if !metadata.is_file() {
            return Err(format!(
                "names helpers.{key} {PLACEHOLDER}/{relative}, which is not a file"
            ));
        }
        if !executable(&metadata) {
            return Err(format!(
                "names helpers.{key} {PLACEHOLDER}/{relative}, which is not executable; \
                 chmod +x it"
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_: &std::fs::Metadata) -> bool {
    true
}

/// Every path `dir`'s `adapter.toml` names, whether it is there or not: whether the directory
/// loads depends on these as well as on the file itself. None for a file that cannot be read.
pub fn named_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = read_regular(&dir.join(FILE)) else { return Vec::new() };
    let Ok(read) = parse(&text) else { return Vec::new() };
    let paths = read.adapter.named_paths().unwrap_or_default();
    paths.into_iter().map(|relative| dir.join(relative)).collect()
}

/// Whether `dir`'s `adapter.toml` names a `differs` helper: its harness keeps a copy of the
/// adapter, which a check compares with the whole directory ([`revision`]). False for a file that
/// cannot be read.
pub fn checks_its_copy(dir: &Path) -> bool {
    let Ok(text) = read_regular(&dir.join(FILE)) else { return false };
    parse(&text).is_ok_and(|read| read.adapter.helpers.differs.is_some())
}

/// A digest of every regular file in the harness directory `dir`, by its path inside it, its
/// length and its bytes: what a check of a harness's copy of the adapter is a check against.
/// Every file counts, Markdown included, since the directory cannot say which of its files a
/// harness's install copies. Checks written down by earlier versions hold the same digest, so it
/// cannot change without making every one of them read as out of date.
pub fn revision(dir: &Path) -> std::io::Result<String> {
    let mut files = regular_files(dir)?;
    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut digest = Sha256::new();
    for (relative, metadata) in files {
        digest.update(relative.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(metadata.len().to_le_bytes());
        std::io::copy(&mut std::fs::File::open(dir.join(&relative))?, &mut digest)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Every regular file under `dir`, by its path inside it, with what `stat` says of it, in no
/// particular order. Regular files only, so that nothing reading them opens a pipe or a device
/// and waits on it. A link to a file is followed, as the loader follows one; a link to a
/// directory is not, since it may lead anywhere.
pub fn regular_files(dir: &Path) -> std::io::Result<Vec<(PathBuf, std::fs::Metadata)>> {
    let mut found = Vec::new();
    collect_regular(dir, Path::new(""), &mut found)?;
    Ok(found)
}

fn collect_regular(
    root: &Path,
    relative: &Path,
    found: &mut Vec<(PathBuf, std::fs::Metadata)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            collect_regular(root, &path, found)?;
            continue;
        }
        let Ok(metadata) = std::fs::metadata(entry.path()) else { continue };
        if metadata.is_file() {
            found.push((path, metadata));
        }
    }
    Ok(())
}

/// Where the next placeholder in `text` starts, and how long it is, either form.
fn next_placeholder(text: &str) -> Option<(usize, usize)> {
    [PLACEHOLDER, JSON_PLACEHOLDER]
        .into_iter()
        .filter_map(|placeholder| text.find(placeholder).map(|at| (at, placeholder.len())))
        .min()
}

/// The path after each placeholder in `text`, up to where `ends_path` says; empty for the
/// directory itself. A placeholder followed by anything but a separator would build a path
/// beside the directory rather than in it, so it is refused.
fn paths_in(text: &str, ends_path: impl Fn(char) -> bool) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some((at, length)) = next_placeholder(rest) {
        rest = &rest[at + length..];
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
    /// Every path the file names with the placeholder in commands or helpers. Printed lines
    /// (`then` and `on_failure`) are for the person to read or paste and are not required to name
    /// files that exist inside the directory.
    fn named_paths(&self) -> Result<Vec<String>, String> {
        let mut paths = Vec::new();
        for word in self.run.iter().flatten() {
            if word.contains(JSON_PLACEHOLDER) {
                return Err(format!(
                    "has {JSON_PLACEHOLDER} in install.run, in {word:?}; it is for a JSON snippet \
                     in a printed line, and a command's word takes the directory as {PLACEHOLDER}"
                ));
            }
            paths.extend(paths_in(word, |_| false)?);
        }
        paths.extend(self.helpers.named().map(|(_, path)| path.to_string()));
        Ok(paths)
    }

    /// Where the helper is for the adapter in `dir`, when the directory ships one.
    pub fn helper(&self, dir: &Path, helper: Helper) -> Option<PathBuf> {
        self.helpers.get(helper).map(|relative| dir.join(relative))
    }

    /// `on_failure` with the placeholder made `dir`, as one shell word, as a printed line is.
    pub fn failure_line(&self, dir: &Path) -> Option<String> {
        self.on_failure.as_ref().map(|line| printed(line, dir))
    }

    /// What installing the adapter in `dir` takes: the placeholder becomes `dir` as it is in a
    /// command's words, and as one shell word in a line printed to be pasted.
    pub fn plan(&self, dir: &Path) -> Plan {
        let raw = dir.display().to_string();
        Plan {
            commands: self
                .run
                .iter()
                .map(|words| Step {
                    words: words.iter().map(|word| word.replace(PLACEHOLDER, &raw)).collect(),
                })
                .collect(),
            then: self.then.iter().map(|line| printed(line, dir)).collect(),
        }
    }
}

/// A line printed to be pasted, with `dir` as one shell word where it says `{dir}`, and that word
/// escaped for a JSON string where it says `{dir:json}`.
fn printed(line: &str, dir: &Path) -> String {
    let word = shell_word(&dir.display().to_string());
    let quoted = serde_json::to_string(&word).unwrap_or_default();
    let in_json = quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or_default();
    // One pass, so a path that itself holds a placeholder is not expanded again.
    let mut expanded = String::new();
    let mut rest = line;
    while let Some((at, length)) = next_placeholder(rest) {
        expanded.push_str(&rest[..at]);
        expanded.push_str(if length == JSON_PLACEHOLDER.len() { in_json } else { &word });
        rest = &rest[at + length..];
    }
    expanded.push_str(rest);
    expanded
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
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// A directory for one test, gone when the test is.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, files: &[(&str, &str)]) -> Scratch {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let instance = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("zeno-adapters-{name}-{}-{instance}", std::process::id()));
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

    /// A settings snippet printed as JSON stays JSON whatever the directory is called, and the
    /// command it holds still finds the directory once a shell reads it.
    #[test]
    fn a_json_placeholder_is_the_shell_word_escaped_for_a_json_string() {
        let snippet = "contract = 1\nname = \"Sprocket\"\n\n[install]\n\
                       then = [\"  \\\"command\\\": \\\"{dir:json}/plugin.js\\\"\"]\n\
                       on_failure = \"see {dir:json}/plugin.js\"\n";
        let scratch = Scratch::new("json", &[("adapter.toml", snippet), ("plugin.js", "")]);
        let read = read(&scratch.0).unwrap().unwrap();
        for dir in [
            "/h/it's mine/sprocket",
            "/h/say \"hi\"/sprocket",
            "/h/plain/sprocket",
            "/h/{dir} \"x\"/sprocket",
        ] {
            let line = read.adapter.plan(Path::new(dir)).then.remove(0);
            let object: serde_json::Value =
                serde_json::from_str(&format!("{{{line}}}")).expect("the line is JSON");
            let command = object["command"].as_str().unwrap();
            let said = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf '%s' {command}")])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(said.stdout).unwrap(), format!("{dir}/plugin.js"));
        }
        let failure = read.adapter.failure_line(Path::new("/h/plain/sprocket"));
        assert_eq!(failure.as_deref(), Some("see /h/plain/sprocket/plugin.js"));
    }

    #[test]
    fn a_json_placeholder_in_a_command_is_refused() {
        let scratch = Scratch::new(
            "json-run",
            &[
                ("adapter.toml", &PLUGIN.replace("\"--into\", \"{dir}\"", "\"{dir:json}\"")),
                ("install.sh", ""),
                ("plugin.js", ""),
            ],
        );
        let refused = read(&scratch.0).unwrap_err();
        assert!(refused.contains("{dir:json} in install.run"), "{refused}");
    }

    #[test]
    fn no_adapter_file_is_no_adapter() {
        let scratch = Scratch::new("none", &[("manifest.toml", "")]);
        assert_eq!(read(&scratch.0), Ok(None));
    }

    #[test]
    fn scratch_directories_with_the_same_name_do_not_remove_each_other() {
        let first = Scratch::new("shared-label", &[("manifest.toml", "")]);
        let second = Scratch::new("shared-label", &[]);
        drop(second);
        assert!(first.0.join("manifest.toml").is_file(), "the first fixture lost its manifest");
    }

    #[test]
    fn reports_defaults_to_false_and_reads_boolean() {
        let plain = "contract = 1\nname = \"WakeSocketOnly\"\n";
        assert!(!parse(plain).unwrap().adapter.reports);
        let reporting = "contract = 1\nname = \"Reporting\"\nreports = true\n";
        assert!(parse(reporting).unwrap().adapter.reports);
        let invalid = "contract = 1\nname = \"Bad\"\nreports = \"yes\"\n";
        assert!(parse(invalid).unwrap_err().contains("not true or false"));
    }

    #[test]
    fn a_path_leading_out_of_the_directory_is_refused() {
        let escaping = PLUGIN.replace("{dir}/install.sh", "{dir}/../outside.sh");
        let scratch = Scratch::new("escape", &[("adapter.toml", &escaping), ("install.sh", "")]);
        std::fs::write(scratch.0.join("../outside.sh"), "").unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(
            refused.contains("{dir}/../outside.sh") && refused.contains("outside its directory"),
            "{refused}"
        );
        let _ = std::fs::remove_file(scratch.0.join("../outside.sh"));
    }

    #[test]
    fn a_link_leading_out_of_the_directory_is_refused() {
        let scratch = Scratch::new("link", &[("adapter.toml", PLUGIN)]);
        std::os::unix::fs::symlink("/etc/hosts", scratch.0.join("install.sh")).unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(
            refused.contains("{dir}/install.sh") && refused.contains("outside its directory"),
            "{refused}"
        );
    }

    #[test]
    fn a_missing_file_or_a_path_beside_the_directory_is_refused() {
        let scratch = Scratch::new("missing", &[("adapter.toml", PLUGIN)]);
        assert!(read(&scratch.0).unwrap_err().contains("does not exist"));
        let beside = PLUGIN.replace("{dir}/install.sh", "{dir}-old/install.sh");
        std::fs::write(scratch.0.join("adapter.toml"), beside).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("followed by something other than /"));
    }

    #[test]
    fn a_missing_path_in_a_printed_line_does_not_fail_load() {
        let scratch = Scratch::new("printed", &[("adapter.toml", PLUGIN), ("install.sh", "")]);
        let loaded = read(&scratch.0).expect("printed line mentioning missing file should load");
        assert!(loaded.is_some());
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
        assert_eq!(named_files(&scratch.0), [scratch.0.join("install.sh"), scratch.0.join("")]);
    }

    const HELPED: &str = "contract = 1\nname = \"Sprocket\"\n\n[install]\n\
                          on_failure = \"see {dir}/README.md\"\n\n[helpers]\n\
                          install = \"{dir}/helpers/install\"\n\
                          differs = \"{dir}/helpers/differs\"\n\
                          refresh = \"{dir}/helpers/refresh\"\n";

    fn helped(name: &str, text: &str) -> Scratch {
        let scratch = Scratch::new(
            name,
            &[
                ("adapter.toml", text),
                ("README.md", ""),
                ("helpers/install", ""),
                ("helpers/differs", ""),
                ("helpers/refresh", ""),
            ],
        );
        for helper in ["install", "differs", "refresh"] {
            let path = scratch.0.join("helpers").join(helper);
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
        scratch
    }

    #[test]
    fn helpers_are_read_as_paths_in_the_directory() {
        let scratch = helped("helpers", HELPED);
        let read = read(&scratch.0).unwrap().unwrap();
        assert!(read.unknown_keys.is_empty(), "{:?}", read.unknown_keys);
        let dir = Path::new("/h/my harnesses/sprocket");
        assert_eq!(read.adapter.helper(dir, Helper::Differs), Some(dir.join("helpers/differs")));
        assert_eq!(
            read.adapter.failure_line(dir).as_deref(),
            Some("see '/h/my harnesses/sprocket'/README.md")
        );
        assert!(named_files(&scratch.0).contains(&scratch.0.join("helpers/refresh")));
    }

    #[test]
    fn a_helper_that_cannot_run_is_refused() {
        let scratch = helped("helper-mode", HELPED);
        std::fs::set_permissions(
            scratch.0.join("helpers/differs"),
            std::os::unix::fs::PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        let refused = read(&scratch.0).unwrap_err();
        assert!(refused.contains("helpers.differs") && refused.contains("chmod +x"), "{refused}");
        std::fs::remove_file(scratch.0.join("helpers/differs")).unwrap();
        std::fs::create_dir(scratch.0.join("helpers/differs")).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("not a file"));
        std::fs::remove_dir(scratch.0.join("helpers/differs")).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("does not exist"));
    }

    #[test]
    fn helpers_that_contradict_the_rest_of_the_file_are_refused() {
        let both = HELPED.replace("[install]\n", "[install]\nrun = [[\"true\"]]\n");
        let scratch = helped("helper-both", &both);
        assert!(read(&scratch.0).unwrap_err().contains("both install.run and helpers.install"));
        let alone = HELPED.replace("differs = \"{dir}/helpers/differs\"\n", "");
        std::fs::write(scratch.0.join("adapter.toml"), alone).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("only one of helpers.differs"));
        let alone = HELPED.replace("refresh = \"{dir}/helpers/refresh\"\n", "");
        std::fs::write(scratch.0.join("adapter.toml"), alone).unwrap();
        assert!(read(&scratch.0).unwrap_err().contains("only one of helpers.differs"));
        for written in ["helpers/differs", "/bin/sh", "{dir}/", "{dir}/a/{dir}"] {
            let elsewhere = HELPED.replace("{dir}/helpers/differs", written);
            std::fs::write(scratch.0.join("adapter.toml"), elsewhere).unwrap();
            let refused = read(&scratch.0).unwrap_err();
            assert!(refused.contains("written {dir}/<path>"), "{written}: {refused}");
        }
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

    const WAKE_SOCKET: &str = "\n[wake_socket]\ntransport = \"unix-line\"\nenvironment = \"SPROCKET_WAKE_SOCKET\"\n\
                         wake = '{\"say\":{text:json}}'\n";

    fn parsed_with(wake_socket: &str) -> Result<Read, String> {
        parse(&format!("contract = 1\nname = \"Sprocket\"\n{wake_socket}"))
    }

    #[test]
    fn a_wake_socket_is_read_with_its_variable_and_its_wake() {
        let read = parsed_with(WAKE_SOCKET).unwrap();
        let wake_socket = read.adapter.wake_socket.unwrap();
        assert_eq!(wake_socket.environment, "SPROCKET_WAKE_SOCKET");
        assert_eq!(wake_socket.encode("hi"), r#"{"say":"hi"}"#);
        assert!(read.unknown_keys.is_empty());
        let newer = parsed_with(&format!("{WAKE_SOCKET}auth = \"x\"\n")).unwrap();
        assert_eq!(newer.unknown_keys, ["wake_socket.auth"]);
    }

    #[test]
    fn a_wake_socket_that_cannot_be_used_keeps_the_file_from_loading() {
        let without = |key: &str| {
            let kept: Vec<_> = WAKE_SOCKET.lines().filter(|line| !line.starts_with(key)).collect();
            parsed_with(&kept.join("\n")).unwrap_err()
        };
        assert!(without("transport").contains("wake socket with no transport"));
        assert!(without("environment").contains("wake socket with no environment"));
        assert!(without("wake").contains("wake socket with no wake"));
        let other = WAKE_SOCKET.replace("unix-line", "dbus");
        assert!(parsed_with(&other).unwrap_err().contains("knows only \"unix-line\""));
        let silent = WAKE_SOCKET.replace("{text:json}", "\\\"hi\\\"");
        assert!(parsed_with(&silent).unwrap_err().contains("wake has no {text:json}"));
        assert!(parsed_with("[wake_socket]\n").unwrap_err().contains("no transport"));
        assert!(parsed_with("wake_socket = 1\n").unwrap_err().contains("not a table"));
        let renamed = WAKE_SOCKET.replace("[wake_socket]", "[inbox]");
        assert!(parsed_with(&renamed).unwrap_err().contains("now called [wake_socket]"));
    }

    #[test]
    fn claude_codes_shipped_wake_socket_wakes_it_with_a_turn_from_the_person() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses/claude");
        let wake_socket = read(&shipped).unwrap().unwrap().adapter.wake_socket.unwrap();
        assert_eq!(wake_socket.environment, "CLAUDE_CODE_MESSAGING_SOCKET");
        let line: serde_json::Value =
            serde_json::from_str(&wake_socket.encode("a \"quoted\"\nline")).unwrap();
        assert_eq!(
            line,
            serde_json::json!({"type": "user", "message": {"role": "user", "content": "a \"quoted\"\nline"}})
        );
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

    /// The digest checks of a harness's copy have recorded since they were first written down:
    /// a change to it reads every earlier check as out of date.
    #[test]
    fn a_revision_is_the_digest_checks_have_always_recorded() {
        let scratch = Scratch::new(
            "pinned",
            &[("adapter.toml", "contract = 1\n"), ("plugin/hooks.json", "{}")],
        );
        assert_eq!(
            revision(&scratch.0).unwrap(),
            "d54be6a89a164f4d8b5cbfeb11319c6e7f8bc89f9740567de35e0f2b839fdd6b"
        );
    }

    #[test]
    fn every_regular_file_counts_toward_a_revision_and_nothing_else_does() {
        let scratch = Scratch::new("regular", &[("plugin/hooks.json", "{}")]);
        let before = revision(&scratch.0).unwrap();
        let fifo = scratch.0.join("plugin/pipe");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        std::os::unix::fs::symlink(std::env::temp_dir(), scratch.0.join("everything")).unwrap();
        assert_eq!(revision(&scratch.0).unwrap(), before, "and it returned");

        std::fs::write(scratch.0.join("README.md"), "# Sprocket\n").unwrap();
        assert_ne!(revision(&scratch.0).unwrap(), before, "Markdown is a file a copy may hold");
    }

    #[test]
    fn only_a_directory_whose_adapter_names_a_differs_helper_checks_its_copy() {
        let helped = "contract = 1\nname = \"Sprocket\"\n[helpers]\ndiffers = \"{dir}/differs\"\n\
                      refresh = \"{dir}/refresh\"\n";
        let checking = Scratch::new("checking", &[(FILE, helped)]);
        assert!(checks_its_copy(&checking.0));
        let plain = Scratch::new("plain", &[(FILE, "contract = 1\nname = \"Sprocket\"\n")]);
        assert!(!checks_its_copy(&plain.0));
        let none = Scratch::new("none", &[]);
        assert!(!checks_its_copy(&none.0));
    }
}
