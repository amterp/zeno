//! What a new pane runs, and with what environment. Pure: `pty.rs` starts it.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_client::environment::{BROWSER, BROWSER_VALUE, SSH_DAEMON};
use zeno_daemon_proto as proto;

use crate::data::Data;
use crate::shell_integration::{self, Integration};

/// Variables the daemon sets itself on every pane, which an inherited or requested copy never
/// overrides: a pane must not be told it is some other pane.
pub(crate) const PANE_NAME: &str = "ZENO_PANE";

/// What the pane was called as it was made: the name somebody gave it, or its callsign. An agent can say it, and `--pane` and `--to` take it. Not kept current, since nothing
/// can change a running process's environment, so `zeno window` says what it is called now.
const PANE_CALLED: &str = "ZENO_PANE_NAME";

/// The callsign its daemon drew the pane (`otter`), which reaches it whatever it is renamed, so
/// an agent can tell others what to call it.
const CALLSIGN: &str = "ZENO_CALLSIGN";

/// Where a pane's command travels to its shell (`argv` says why), which the command and
/// everything it starts can also read.
pub(crate) const PANE_COMMAND: &str = "ZENO_PANE_COMMAND";

/// The daemon's own executable and its socket, so a program in the pane can reach the daemon
/// that owns it with no window involved: `"$ZENO_DAEMON" report` is how an agent's hooks say
/// what it is doing. The executable rather than a `zeno` on `PATH`, because it is the one
/// program certain to be on every machine with panes, a devenv included. Named through a link
/// beside the socket (`server::point_link`), which follows the pane to whichever daemon holds it
/// after a handoff, so a daemon's directory can go once no daemon runs from it.
pub(crate) const DAEMON: &str = "ZENO_DAEMON";
pub(crate) const DAEMON_SOCKET: &str = "ZENO_DAEMON_SOCKET";

pub(crate) fn ssh_daemon(inherited: &[(OsString, OsString)]) -> bool {
    inherited.iter().any(|(name, value)| name == SSH_DAEMON && value == "1")
}

/// Whether `name` is one of the variables the daemon sets on every pane itself.
pub(crate) fn is_reserved(name: &str) -> bool {
    [
        PANE_NAME,
        PANE_CALLED,
        CALLSIGN,
        PANE_COMMAND,
        DAEMON,
        DAEMON_SOCKET,
        crate::program_resume::TOKEN_ENV,
    ]
    .contains(&name)
}

/// How a pane's programs reach the daemon that owns it.
#[derive(Debug, Clone)]
pub(crate) struct Reachable {
    /// The link beside the socket, or the executable itself where the link could not be made.
    /// Absent when the daemon could not find its own executable.
    pub(crate) daemon: Option<PathBuf>,
    pub(crate) socket: PathBuf,
}

/// Variables dropped from what the daemon inherited. A daemon a developer started by hand from
/// inside a Zeno pane carries that pane's name, window and command, and a pane that inherited
/// them would drive the wrong window. The requested environment supplies the right
/// `ZENO_SOCKET`; the daemon supplies the others. `ZENO_LOG_FILE` names the log of the run
/// that started the daemon, which the daemon outlives: a `zeno` run in a pane would write
/// into that run's file, so only a pane's create may name one. `ZENO_HOME` tells this daemon
/// where its own directories live (such as `~/.zeno-dev` under `tools/run-checkout`) and stops
/// at the daemon so panes do not redirect `tools/install-main` or other tools to that dev home.
const NOT_INHERITED: &[&str] = &[
    PANE_NAME,
    PANE_CALLED,
    CALLSIGN,
    "ZENO_HOME",
    "ZENO_SOCKET",
    PANE_COMMAND,
    DAEMON,
    DAEMON_SOCKET,
    SSH_DAEMON,
    "ZENO_LOG_FILE",
    crate::program_resume::TOKEN_ENV,
    #[cfg(debug_assertions)]
    crate::test_clock::SOCKET,
];

/// Where Ghostty's integration finds the `ghostty` its ssh features run, and the directory its
/// `path` feature appends to the PATH (`Data::bin`).
const BIN_DIR: &str = "GHOSTTY_BIN_DIR";

/// Variables from a Ghostty the daemon was started in - its resources, its binary, its surface -
/// which describe that terminal rather than this pane. A requested copy is still honored.
const GHOSTTY_PREFIX: &str = "GHOSTTY_";

/// What a pane starts: `shell`, with Ghostty's integration for it from `scripts`, running the
/// pane's command first if it has one. `environment` is the pane's, from [`environment`].
pub(crate) fn start(
    shell: &str,
    login: bool,
    runs_command: bool,
    mut environment: Vec<(OsString, OsString)>,
    scripts: &Path,
) -> (Vec<String>, Vec<(OsString, OsString)>) {
    let integration = shell_integration::for_shell(shell, &environment, scripts);
    let commands = environment.iter().any(|(name, value)| name == BIN_DIR && !value.is_empty());
    let argv = argv(shell, login, runs_command, commands, &integration, None);
    // A command's shell runs it clean; the integration is for the shell it becomes, and the
    // exec line carries it there (`argv`).
    if !runs_command {
        for (name, value) in &integration.environment {
            put(&mut environment, name, value);
        }
    }
    (argv, environment)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResumeCommand<'a> {
    pub(crate) daemon: &'a str,
    pub(crate) channel: i32,
}

pub(crate) fn resume(
    shell: &str,
    login: bool,
    environment: &[(OsString, OsString)],
    scripts: &Path,
    command: ResumeCommand<'_>,
) -> Vec<String> {
    let integration = shell_integration::for_shell(shell, environment, scripts);
    let commands = environment.iter().any(|(name, value)| name == BIN_DIR && !value.is_empty());
    argv(shell, login, true, commands, &integration, Some(command))
}

/// The argv a pane starts with.
///
/// An interactive shell, a login one unless asked otherwise (MIP-3, section 3). A command runs
/// through that shell, which then replaces itself with an interactive shell, so the command
/// starts with no typed input for a program to discard, and the pane drops to a shell when the
/// command exits.
///
/// The command reaches the shell in [`PANE_COMMAND`] and runs through `eval`, rather than being
/// written into the script. Written in, an open quote, a trailing backslash or an unfinished
/// heredoc would swallow the `exec` after it and the pane would close. Through `eval` it is a
/// shell error like any other, and the `exec` still runs. `eval "$VARIABLE"` means the same in
/// sh, bash, zsh and fish - but see [`Language::evaluate`] for how each is asked.
///
/// Only the interactive shell gets the integration. Given to the shell that runs the command,
/// it would be undone before the `exec`: zsh's `.zshenv` and fish's script each take their own
/// injection back out as they load, so the shell exec'd after would start without it, and
/// bash's `ENV` would reach the command and everything it starts. So the shell that ran the
/// command exports the integration's variables itself just before its `exec`, rather than
/// handing them to `env`: `env` would be found through a `PATH` the command may have changed,
/// and reads any argument containing `=` as another variable, a shell's path included.
///
/// Without the integration, nothing gives the command the `path` feature either, so with
/// `commands` the script first appends [`BIN_DIR`] to the PATH as that feature would. It runs
/// after the login profile, which a `-l -c` shell reads before its script.
fn argv(
    shell: &str,
    login: bool,
    runs_command: bool,
    commands: bool,
    integration: &Integration,
    resume: Option<ResumeCommand<'_>>,
) -> Vec<String> {
    let flags: &[&str] = if login { &["-l", "-i"] } else { &["-i"] };
    let mut argv = vec![shell.to_string()];
    if runs_command {
        let language = Language::of(shell);
        argv.extend(flags.iter().map(|flag| (*flag).to_string()));
        let mut script = Vec::new();
        if commands {
            script.push(language.append_to_path(BIN_DIR));
        }
        script.push(run_started(language));
        if resume.is_some() {
            script.push(language.positional().to_string());
        } else {
            script.push(format!("{} \"${PANE_COMMAND}\"", language.evaluate()));
        }
        script.push(run_ended(language));
        script.extend(
            integration.environment.iter().map(|(name, value)| language.export(name, value)),
        );
        let mut exec = vec!["exec".to_string()];
        if let Some(resume) = resume {
            exec.push(language.quote(resume.daemon));
            exec.push("resume-shell".to_string());
            exec.push(resume.channel.to_string());
        }
        exec.push(language.quote(shell));
        exec.extend(integration.arguments.iter().cloned());
        exec.extend(flags.iter().map(|flag| (*flag).to_string()));
        script.push(exec.join(" "));
        argv.push("-c".to_string());
        argv.push(script.join("\n"));
        if let Some(resume) = resume {
            if language != Language::Fish {
                argv.push(shell.to_string());
            }
            argv.extend([
                resume.daemon.to_owned(),
                "exec-resume".to_owned(),
                resume.channel.to_string(),
            ]);
        }
    } else {
        argv.extend(integration.arguments.iter().cloned());
        argv.extend(flags.iter().map(|flag| (*flag).to_string()));
    }
    argv
}

/// The line that tells the daemon the command starts now, so that what the login profile and rc
/// files ran before it is not read as the command ([`zeno_detect::RUN_STARTED_OSC`]). `printf`
/// is a builtin in sh, dash, bash, zsh and fish, so writing it starts no process to be read in
/// the command's place, and each of them reads this single-quoted format the same way. Asked for
/// past any function a profile defines by that name: `command` in a POSIX shell, which has no
/// `builtin`, and `builtin` in zsh and fish, whose `command` would run an external `printf`.
fn run_started(language: Language) -> String {
    let printf = match language {
        Language::Posix => "command printf",
        Language::Zsh | Language::Fish => "builtin printf",
    };
    format!("{printf} '\\033]{}\\007'", zeno_detect::RUN_STARTED_OSC)
}

/// The line that tells the daemon the status the command just ended with
/// ([`zeno_detect::RUN_ENDED_OSC`]). It has to be the line after the command's own, since any
/// line between would replace the status. Nothing else says it: the script's next act is to
/// replace itself with a shell.
fn run_ended(language: Language) -> String {
    let (printf, status) = match language {
        Language::Posix => ("command printf", "\"$?\""),
        Language::Zsh => ("builtin printf", "\"$?\""),
        Language::Fish => ("builtin printf", "$status"),
    };
    format!("{printf} '\\033]{};%s\\007' {status}", zeno_detect::RUN_ENDED_OSC)
}

/// Which language the exec line is written in, from the shell's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    Posix,
    Zsh,
    Fish,
}

/// Has the shell of `environment`, which was made to run a command, run `command`.
pub(crate) fn set_command(environment: &mut [(OsString, OsString)], command: &str) {
    if let Some((_, value)) = environment.iter_mut().find(|(name, _)| name == PANE_COMMAND) {
        *value = command.into();
    }
}

/// `argv` as a command line for the shell at `shell` to run, every word quoted for that shell.
pub(crate) fn command_line(shell: &str, argv: &[String]) -> String {
    let language = Language::of(shell);
    argv.iter().map(|word| language.quote(word)).collect::<Vec<_>>().join(" ")
}

/// `command` with `variables` set for it alone, as `NAME=value` words ahead of it, which sh,
/// bash, zsh and fish (since 3.1) all read that way. Each name is a variable's name, which needs
/// no quoting; each value is quoted for the shell at `shell`.
pub(crate) fn with_variables(shell: &str, variables: &[(&str, &str)], command: &str) -> String {
    let language = Language::of(shell);
    variables
        .iter()
        .map(|(name, value)| format!("{name}={}", language.quote(value)))
        .chain(std::iter::once(command.to_string()))
        .collect::<Vec<_>>()
        .join(" ")
}

impl Language {
    fn positional(self) -> &'static str {
        match self {
            Self::Fish => "command $argv",
            Self::Posix | Self::Zsh => "command \"$@\"",
        }
    }
    fn of(shell: &str) -> Language {
        match shell.rsplit('/').next() {
            Some("zsh") => Language::Zsh,
            Some("fish") => Language::Fish,
            _ => Language::Posix,
        }
    }

    /// How the command is evaluated.
    ///
    /// `eval` is a special builtin in a POSIX shell, and a syntax error inside one abandons the
    /// rest of the script: dash, Debian's and Ubuntu's `/bin/sh`, then never reaches the `exec`,
    /// and the pane is left in the shell that ran the command rather than a login shell of its
    /// own. `command` takes the special status away, so the error is an ordinary failure and the
    /// script goes on. zsh and fish read `command eval` as an external program called `eval`, and
    /// neither needs it.
    fn evaluate(self) -> &'static str {
        match self {
            Language::Posix => "command eval",
            Language::Zsh | Language::Fish => "eval",
        }
    }

    /// `text` as one word. fish's single quotes take `\\` and `\'` as escapes, where a POSIX
    /// shell's take nothing, so a value ending in a backslash would leave fish's string open.
    fn quote(self, text: &str) -> String {
        match self {
            Language::Posix | Language::Zsh => format!("'{}'", text.replace('\'', r"'\''")),
            Language::Fish => format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'")),
        }
    }

    /// Appends the directory `variable` names to the PATH unless it is there already, as
    /// Ghostty's `path` feature does. `variable` is always [`BIN_DIR`], so the line is fixed text.
    fn append_to_path(self, variable: &str) -> String {
        match self {
            Language::Posix | Language::Zsh => format!(
                "case \":$PATH:\" in *\":${variable}:\"*) ;; \
                 *) export PATH=\"$PATH:${variable}\" ;; esac"
            ),
            Language::Fish => {
                format!("contains -- \"${variable}\" $PATH; or set -gx PATH $PATH \"${variable}\"")
            }
        }
    }

    /// Exports `name` to what the shell execs. `name` is one of the integration's own, never
    /// anything a request supplied, so it needs no quoting.
    fn export(self, name: &str, value: &str) -> String {
        match self {
            Language::Posix | Language::Zsh => format!("export {name}={}", self.quote(value)),
            Language::Fish => format!("set -gx {name} {}", self.quote(value)),
        }
    }
}

/// The terminal a pane runs as. The daemon carries its terminfo entry, and the headless
/// terminal answers XTGETTCAP under the same name, so a program that asks gets the same answer
/// both ways.
pub(crate) const TERM: &str = "xterm-ghostty";

/// The Ghostty a pane runs in, as far as a program is concerned: the pinned one (`build.rs`).
/// XTVERSION answers with it too (`screen.rs`), so the two agree.
pub(crate) const GHOSTTY_VERSION: &str = env!("ZENO_GHOSTTY_VERSION");

/// The features Ghostty's shell integration is told to use, which its scripts read, and which
/// Ghostty sets whether or not a script was loaded, each as the settings say (`proto::Shell`).
/// `ssh-terminfo` and `ssh-env` (on unless set off) wrap `ssh` so that the host it reaches is
/// given the entry and the terminal's name, through `$GHOSTTY_BIN_DIR/ghostty +ssh`, which is
/// Zeno's stand-in (`data.rs`). `sudo` (off unless set on) wraps `sudo` so that it keeps
/// `$TERMINFO`, which sudo's reset environment would drop; that needs a sudoers rule allowing
/// SETENV, and breaks sudo under one that does not, which is why it is off. `path` appends that
/// directory to the PATH once the login profile has run, for the `zeno` it holds: a profile
/// can set PATH outright, as Debian's /etc/profile does, and drop the commands directory the
/// daemon was handed. The stand-in `ghostty` comes with it, last, and passes anything but `+ssh`
/// to a real one earlier on the PATH.
///
/// `cursor` makes every prompt set a bar cursor, blinking or steady as `cursor-style-blink` is,
/// which is Ghostty's rule and applies here while the app's `[cursor]` names no shape. A shape it
/// names is left alone at the prompt too: Zeno turns the integration on without being asked,
/// so the person asked for that shape and never for a bar. With no settings from an app yet, as
/// in a daemon no window has reached, this is Ghostty's default, a blinking bar.
fn shell_features(cursor: Option<&proto::Cursor>, shell: &proto::Shell) -> String {
    let named = cursor.is_some_and(|cursor| cursor.style() != proto::CursorStyle::Unspecified);
    let blink = cursor.and_then(|cursor| cursor.blink).unwrap_or(true);
    let mut features = Vec::new();
    if !named {
        features.push(if blink { "cursor:blink" } else { "cursor:steady" });
    }
    features.push("path");
    if shell.ssh_env.unwrap_or(true) {
        features.push("ssh-env");
    }
    if shell.ssh_terminfo.unwrap_or(true) {
        features.push("ssh-terminfo");
    }
    if shell.sudo.unwrap_or(false) {
        features.push("sudo");
    }
    features.push("title");
    features.join(",")
}

/// Which pane an environment is for: its id, and what it is called.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Which<'a> {
    pub(crate) pane: &'a str,
    pub(crate) name: &'a str,
    pub(crate) callsign: &'a str,
}

/// The settings a pane's environment follows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings<'a> {
    pub(crate) shell: &'a proto::Shell,
    pub(crate) cursor: Option<&'a proto::Cursor>,
}

/// A pane's environment: what the daemon inherited, less what names another pane or describes
/// another terminal, plus what the request asked for, plus what the daemon sets itself.
///
/// The pane says it is Ghostty (`TERM_PROGRAM`), because it is a Ghostty terminal and programs
/// key features on that name; `ZENO_PANE` and `ZENO_SOCKET` are what say it is Zeno's.
/// Its terminfo entry is the daemon's, through `TERMINFO_DIRS`, ahead of whatever else was
/// there and with an empty entry after it so the system's database is still searched.
/// `TERMINFO` is not the daemon's data directory, as it is Ghostty.app's in Ghostty's panes,
/// because tic writes into `TERMINFO` when it can, and the daemon's data can be a signed bundle.
/// With the `sudo` feature it is the pane's `~/.terminfo`, which sudo then carries, and which
/// [`put_entry_in_home`] gives the entry; otherwise it is unset, so one inherited from another
/// terminal does not decide which entry the pane gets.
pub(crate) fn environment(
    inherited: &[(OsString, OsString)],
    requested: &HashMap<String, String>,
    which: Which<'_>,
    command: Option<&str>,
    data: &Data,
    reachable: &Reachable,
    settings: Settings<'_>,
) -> Vec<(OsString, OsString)> {
    let Settings { shell, cursor } = settings;
    let mut environment: Vec<(OsString, OsString)> = inherited
        .iter()
        .filter(|(name, _)| !NOT_INHERITED.iter().any(|dropped| name == OsStr::new(dropped)))
        .filter(|(name, _)| !name.to_string_lossy().starts_with(GHOSTTY_PREFIX))
        .cloned()
        .collect();
    let mut requested: Vec<_> = requested.iter().collect();
    requested.sort();
    // Older daemons need the window to send the shim. Treat that request as a default here.
    let ssh = ssh_daemon(inherited);
    for (name, value) in requested {
        if ssh
            && name == BROWSER
            && value == BROWSER_VALUE
            && environment.iter().any(|(name, _)| name == BROWSER)
        {
            continue;
        }
        if !is_reserved(name) {
            put(&mut environment, name, value);
        }
    }
    let existing = environment.iter().find(|(name, _)| name == "TERMINFO_DIRS");
    let terminfo = data.terminfo();
    let dirs = terminfo_dirs(&terminfo, existing.map(|(_, dirs)| dirs.as_os_str()));
    put(&mut environment, "TERMINFO_DIRS", dirs);
    put(&mut environment, "TERM", TERM);
    put(&mut environment, "COLORTERM", "truecolor");
    put(&mut environment, "TERM_PROGRAM", "ghostty");
    put(&mut environment, "TERM_PROGRAM_VERSION", GHOSTTY_VERSION);
    put(&mut environment, "GHOSTTY_SHELL_FEATURES", shell_features(cursor, shell));
    put(&mut environment, PANE_NAME, which.pane);
    put(&mut environment, PANE_CALLED, which.name);
    put(&mut environment, CALLSIGN, which.callsign);
    if let Some(command) = command {
        put(&mut environment, PANE_COMMAND, command);
    }
    // Another terminal's claim, which Ghostty drops for the same reason.
    environment.retain(|(name, _)| name != "VTE_VERSION");
    environment.retain(|(name, _)| name != "TERMINFO");
    if shell.sudo.unwrap_or(false)
        && let Some(home) = home_terminfo(&environment)
    {
        put(&mut environment, "TERMINFO", home);
    }
    put(&mut environment, BIN_DIR, data.bin());
    if let Some(daemon) = &reachable.daemon {
        put(&mut environment, DAEMON, daemon);
    }
    put(&mut environment, DAEMON_SOCKET, &reachable.socket);
    environment
}

/// The pane a scheduled command belongs to, by its id.
pub(crate) const SCHEDULE_PANE: &str = "ZENO_SCHEDULE_PANE";

/// That pane's callsign.
pub(crate) const SCHEDULE_CALLSIGN: &str = "ZENO_SCHEDULE_CALLSIGN";

/// The environment of a command the daemon runs at a set time (`crate::schedules`): what the
/// daemon inherited, less what names some other pane or window, with `zeno` on its `PATH`
/// and the daemon to ask.
///
/// A schedule that belongs to a pane is told the pane under names of its own, never as
/// `ZENO_PANE`: that variable says which pane a program is, so a command carrying it would
/// post messages as the pane's agent, and a post to the pane itself, the way to wake its agent
/// at a set time, is refused as addressed to its own author.
pub(crate) fn run_environment(
    inherited: &[(OsString, OsString)],
    bins: &[PathBuf],
    reachable: &Reachable,
    pane: Option<Which<'_>>,
    window_socket: Option<&str>,
) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = inherited
        .iter()
        .filter(|(name, _)| !NOT_INHERITED.iter().any(|dropped| name == OsStr::new(dropped)))
        .filter(|(name, _)| !name.to_string_lossy().starts_with(GHOSTTY_PREFIX))
        .cloned()
        .collect();
    let existing = environment
        .iter()
        .find(|(name, _)| name == "PATH")
        .map_or_else(|| OsString::from("/usr/bin:/bin:/usr/sbin:/sbin"), |(_, path)| path.clone());
    let already: Vec<PathBuf> = std::env::split_paths(&existing).collect();
    let first = bins.iter().filter(|bin| !already.contains(bin)).cloned();
    if let Ok(path) = std::env::join_paths(first.chain(already.iter().cloned())) {
        put(&mut environment, "PATH", path);
    }
    if let Some(which) = pane {
        put(&mut environment, SCHEDULE_PANE, which.pane);
        put(&mut environment, SCHEDULE_CALLSIGN, which.callsign);
    }
    if let Some(window) = window_socket {
        put(&mut environment, "ZENO_SOCKET", window);
    }
    if let Some(daemon) = &reachable.daemon {
        put(&mut environment, DAEMON, daemon);
    }
    put(&mut environment, DAEMON_SOCKET, &reachable.socket);
    environment
}

/// `~/.terminfo` for the environment's `HOME`.
fn home_terminfo(environment: &[(OsString, OsString)]) -> Option<PathBuf> {
    let (_, home) = environment.iter().find(|(name, _)| name == "HOME")?;
    Some(Path::new(home).join(".terminfo"))
}

/// Copies the daemon's compiled entries into `~/.terminfo` where it has none of the same name,
/// for the `sudo` feature, which has root read the pane's `TERMINFO`. An entry already there is
/// the person's, and stays: `~/.terminfo` is theirs to keep current.
pub(crate) fn put_entry_in_home(environment: &[(OsString, OsString)], data: &Data) {
    let Some(home) = home_terminfo(environment) else { return };
    let Ok(letters) = std::fs::read_dir(data.terminfo()) else { return };
    for letter in letters.flatten().filter(|entry| entry.path().is_dir()) {
        let Ok(entries) = std::fs::read_dir(letter.path()) else { continue };
        for entry in entries.flatten() {
            let target = home.join(letter.file_name()).join(entry.file_name());
            if target.exists() {
                continue;
            }
            let copied = std::fs::create_dir_all(target.parent().unwrap_or(&home))
                .and_then(|()| std::fs::copy(entry.path(), &target));
            if let Err(error) = copied {
                log::warn(
                    "daemon.spawn.terminfo_not_copied",
                    fields! {
                        "to" => target.display(),
                        "error" => error,
                        "impact" => "root, through sudo, may not find this terminal's terminfo entry",
                        "check" => "that ~/.terminfo is writable, or turn [shell] sudo off",
                    },
                );
            }
        }
    }
}

/// The daemon's terminfo directory, then `existing`, then an empty entry, which ncurses reads as
/// its own compiled-in database. Without one, setting `TERMINFO_DIRS` at all would stop the
/// system's entries being found. An `existing` list that already has one keeps its own place.
fn terminfo_dirs(terminfo: &Path, existing: Option<&OsStr>) -> OsString {
    let mut dirs = OsString::from(terminfo);
    dirs.push(":");
    if let Some(existing) = existing.filter(|existing| !existing.is_empty()) {
        dirs.push(existing);
        if !existing.to_string_lossy().split(':').any(str::is_empty) {
            dirs.push(":");
        }
    }
    dirs
}

/// Sets `name`, replacing any value it had.
fn put(environment: &mut Vec<(OsString, OsString)>, name: &str, value: impl AsRef<OsStr>) {
    environment.retain(|(existing, _)| existing != OsStr::new(name));
    environment.push((name.into(), value.as_ref().into()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_alone_is_interactive_and_login_unless_asked_otherwise() {
        assert_eq!(
            argv("/bin/zsh", true, false, false, &Integration::default(), None),
            ["/bin/zsh", "-l", "-i"]
        );
        assert_eq!(
            argv("/bin/zsh", false, false, false, &Integration::default(), None),
            ["/bin/zsh", "-i"]
        );
    }

    #[test]
    fn a_command_is_evaluated_and_then_the_shell_becomes_itself() {
        assert_eq!(
            argv("/bin/zsh", true, true, false, &Integration::default(), None),
            [
                "/bin/zsh",
                "-l",
                "-i",
                "-c",
                "builtin printf '\\033]7578\\007'\neval \"$ZENO_PANE_COMMAND\"\nbuiltin printf '\\033]7579;%s\\007' \"$?\"\nexec '/bin/zsh' -l -i"
            ]
        );
        assert_eq!(
            argv("/opt/it's/fish", false, true, false, &Integration::default(), None),
            [
                "/opt/it's/fish",
                "-i",
                "-c",
                "builtin printf '\\033]7578\\007'\neval \"$ZENO_PANE_COMMAND\"\nbuiltin printf '\\033]7579;%s\\007' $status\nexec '/opt/it\\'s/fish' -i"
            ]
        );
        assert_eq!(
            argv("/bin/sh", true, true, false, &Integration::default(), None),
            [
                "/bin/sh",
                "-l",
                "-i",
                "-c",
                "command printf '\\033]7578\\007'\ncommand eval \"$ZENO_PANE_COMMAND\"\ncommand printf '\\033]7579;%s\\007' \"$?\"\nexec '/bin/sh' -l -i"
            ]
        );
    }

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect()
    }

    fn sorted(mut environment: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
        environment.sort();
        environment
    }

    const DATA: &str = "/data";

    fn reachable() -> Reachable {
        Reachable {
            daemon: Some("/opt/zeno/zeno-daemon".into()),
            socket: "/run/daemon.sock".into(),
        }
    }

    #[test]
    fn the_pane_is_named_by_the_daemon_and_nothing_else() {
        let inherited = pairs(&[
            ("PATH", "/bin"),
            ("ZENO_HOME", "/stale-home"),
            ("ZENO_PANE", "p-stale"),
            ("ZENO_PANE_NAME", "stale"),
            ("ZENO_SOCKET", "/stale.sock"),
            ("ZENO_PANE_COMMAND", "stale"),
            ("ZENO_DAEMON_SOCKET", "/stale-daemon.sock"),
            ("ZENO_LOG_FILE", "/stale-run.jsonl"),
            ("COLORTERM", "24bit"),
        ]);
        let requested = HashMap::from([
            ("ZENO_SOCKET".to_string(), "/window.sock".to_string()),
            ("ZENO_PANE".to_string(), "p-requested".to_string()),
            ("ZENO_PANE_NAME".to_string(), "requested".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("ZENO_DAEMON".to_string(), "/requested/daemon".to_string()),
        ]);
        let environment = environment(
            &inherited,
            &requested,
            Which { pane: "p1", name: "builder", callsign: "otter" },
            None,
            &Data::unchecked(PathBuf::from(DATA)),
            &reachable(),
            Settings { shell: &proto::Shell::default(), cursor: None },
        );
        assert_eq!(
            sorted(environment),
            sorted(pairs(&[
                ("COLORTERM", "truecolor"),
                ("ZENO_DAEMON", "/opt/zeno/zeno-daemon"),
                ("ZENO_DAEMON_SOCKET", "/run/daemon.sock"),
                ("ZENO_PANE", "p1"),
                ("ZENO_PANE_NAME", "builder"),
                ("ZENO_CALLSIGN", "otter"),
                ("ZENO_SOCKET", "/window.sock"),
                ("PATH", "/usr/bin"),
                ("TERM", "xterm-ghostty"),
                ("GHOSTTY_BIN_DIR", "/data/bin"),
                ("TERMINFO_DIRS", "/data/terminfo:"),
                ("TERM_PROGRAM", "ghostty"),
                ("TERM_PROGRAM_VERSION", GHOSTTY_VERSION),
                ("GHOSTTY_SHELL_FEATURES", "cursor:blink,path,ssh-env,ssh-terminfo,title"),
            ]))
        );
    }

    /// `sudo` wraps sudo to keep `TERMINFO`, which is then the pane's `~/.terminfo`: where the
    /// daemon puts the entry, and where tic writes, rather than the daemon's own data directory.
    /// The ssh features follow their settings.
    #[test]
    fn the_shell_features_follow_the_settings() {
        let inherited = pairs(&[("HOME", "/home/me"), ("TERMINFO", "/elsewhere")]);
        let shell = |ssh_env, ssh_terminfo, sudo| proto::Shell {
            ssh_env: Some(ssh_env),
            ssh_terminfo: Some(ssh_terminfo),
            sudo: Some(sudo),
            ..proto::Shell::default()
        };
        let data = Data::unchecked(PathBuf::from(DATA));
        let find = |environment: &[(OsString, OsString)], name: &str| {
            environment
                .iter()
                .find(|(found, _)| found == name)
                .map(|(_, value)| value.to_string_lossy().into_owned())
        };
        let with = |shell: &proto::Shell| {
            environment(
                &inherited,
                &HashMap::new(),
                Which { pane: "p1", name: "otter", callsign: "otter" },
                None,
                &data,
                &reachable(),
                Settings { shell, cursor: None },
            )
        };

        let sudo = with(&shell(true, true, true));
        assert_eq!(
            find(&sudo, "GHOSTTY_SHELL_FEATURES").as_deref(),
            Some("cursor:blink,path,ssh-env,ssh-terminfo,sudo,title")
        );
        assert_eq!(find(&sudo, "TERMINFO").as_deref(), Some("/home/me/.terminfo"));

        let none = with(&shell(false, false, false));
        assert_eq!(
            find(&none, "GHOSTTY_SHELL_FEATURES").as_deref(),
            Some("cursor:blink,path,title")
        );
        assert_eq!(find(&none, "TERMINFO"), None, "an inherited TERMINFO would pick the entry");
    }

    #[test]
    fn the_pane_is_a_ghostty_terminal_whatever_it_inherited_or_asked() {
        let inherited = pairs(&[
            ("TERM", "xterm-256color"),
            ("TERM_PROGRAM", "Apple_Terminal"),
            ("VTE_VERSION", "7600"),
            ("GHOSTTY_RESOURCES_DIR", "/Applications/Ghostty.app/Contents/Resources/ghostty"),
            ("TERMINFO_DIRS", "/opt/terminfo"),
            ("TERMINFO", "/Applications/Ghostty.app/Contents/Resources/terminfo"),
        ]);
        let requested = HashMap::from([
            ("TERM".to_string(), "vt100".to_string()),
            ("GHOSTTY_ASKED".to_string(), "kept".to_string()),
            ("TERMINFO".to_string(), "/mine".to_string()),
        ]);
        let environment = environment(
            &inherited,
            &requested,
            Which { pane: "p1", name: "otter", callsign: "otter" },
            None,
            &Data::unchecked(PathBuf::from(DATA)),
            &reachable(),
            Settings { shell: &proto::Shell::default(), cursor: None },
        );
        assert_eq!(
            sorted(environment),
            sorted(pairs(&[
                ("COLORTERM", "truecolor"),
                ("GHOSTTY_ASKED", "kept"),
                ("ZENO_DAEMON", "/opt/zeno/zeno-daemon"),
                ("ZENO_DAEMON_SOCKET", "/run/daemon.sock"),
                ("ZENO_PANE", "p1"),
                ("ZENO_PANE_NAME", "otter"),
                ("ZENO_CALLSIGN", "otter"),
                ("TERM", "xterm-ghostty"),
                ("GHOSTTY_BIN_DIR", "/data/bin"),
                ("TERMINFO_DIRS", "/data/terminfo:/opt/terminfo:"),
                ("TERM_PROGRAM", "ghostty"),
                ("TERM_PROGRAM_VERSION", GHOSTTY_VERSION),
                ("GHOSTTY_SHELL_FEATURES", "cursor:blink,path,ssh-env,ssh-terminfo,title"),
            ]))
        );
    }

    #[test]
    fn the_prompt_cursor_follows_the_apps_cursor_as_ghostty_does() {
        let cursor = |style, blink| proto::Cursor { style: style as i32, blink };
        let unnamed = proto::CursorStyle::Unspecified;
        let default = proto::Shell::default();
        assert_eq!(shell_features(None, &default), "cursor:blink,path,ssh-env,ssh-terminfo,title");
        assert_eq!(
            shell_features(Some(&cursor(unnamed, None)), &default),
            "cursor:blink,path,ssh-env,ssh-terminfo,title"
        );
        assert_eq!(
            shell_features(Some(&cursor(unnamed, Some(false))), &default),
            "cursor:steady,path,ssh-env,ssh-terminfo,title"
        );
        let block = cursor(proto::CursorStyle::Block, Some(false));
        assert_eq!(shell_features(Some(&block), &default), "path,ssh-env,ssh-terminfo,title");
        assert_eq!(
            shell_features(Some(&cursor(proto::CursorStyle::Bar, None)), &default),
            "path,ssh-env,ssh-terminfo,title"
        );
    }

    #[test]
    fn the_systems_terminfo_is_still_searched_after_the_daemons() {
        let dirs = |existing: Option<&str>| {
            terminfo_dirs(Path::new("/data/terminfo"), existing.map(OsStr::new))
                .into_string()
                .unwrap()
        };
        assert_eq!(dirs(None), "/data/terminfo:");
        assert_eq!(dirs(Some("")), "/data/terminfo:");
        assert_eq!(dirs(Some("/opt/terminfo")), "/data/terminfo:/opt/terminfo:");
        assert_eq!(dirs(Some("/a::/b")), "/data/terminfo:/a::/b");
    }

    #[test]
    fn the_version_is_the_pinned_ghostty() {
        let pin = include_str!("../../../deps/ghostty.pin").trim();
        let (version, commit) = GHOSTTY_VERSION.split_once('+').unwrap();
        assert_eq!(commit, &pin[..8]);
        assert!(version.starts_with(|c: char| c.is_ascii_digit()), "{version}");
    }

    #[test]
    fn a_shell_pane_starts_integrated() {
        let (argv, environment) =
            start("/usr/bin/bash", true, false, pairs(&[("HISTFILE", "/h")]), Path::new("/s"));
        assert_eq!(argv, ["/usr/bin/bash", "--posix", "-l", "-i"]);
        assert_eq!(
            sorted(environment),
            sorted(pairs(&[
                ("HISTFILE", "/h"),
                ("ENV", "/s/bash/ghostty.bash"),
                ("GHOSTTY_BASH_INJECT", "1"),
            ]))
        );
    }

    #[test]
    fn a_command_runs_clean_and_the_shell_it_becomes_is_integrated() {
        let (argv, environment) = start("/bin/zsh", true, true, Vec::new(), Path::new("/s"));
        assert_eq!(
            argv,
            [
                "/bin/zsh",
                "-l",
                "-i",
                "-c",
                "builtin printf '\\033]7578\\007'\neval \"$ZENO_PANE_COMMAND\"\nbuiltin printf '\\033]7579;%s\\007' \"$?\"\nexport ZDOTDIR='/s/zsh'\nexec '/bin/zsh' -l -i"
            ]
        );
        assert!(environment.is_empty(), "{environment:?}");

        let (argv, _) = start("/bin/bash", false, true, Vec::new(), Path::new("/it's"));
        if !cfg!(target_os = "macos") {
            assert_eq!(
                argv[3],
                "command printf '\\033]7578\\007'\ncommand eval \"$ZENO_PANE_COMMAND\"\ncommand printf '\\033]7579;%s\\007' \"$?\"\n\
                 export ENV='/it'\\''s/bash/ghostty.bash'\n\
                 export GHOSTTY_BASH_INJECT='1'\n\
                 exec '/bin/bash' --posix -i"
            );
        }
    }

    /// A login profile can set PATH outright, as Debian's /etc/profile does, and a command's
    /// shell carries no integration to add the daemon's commands back, so the script does.
    #[test]
    fn a_command_finds_the_daemons_commands_whatever_its_profile_did() {
        let bin = pairs(&[("GHOSTTY_BIN_DIR", "/d/bin")]);
        let (argv, _) = start("/bin/zsh", true, true, bin.clone(), Path::new("/s"));
        assert_eq!(
            argv[4].lines().next(),
            Some(
                "case \":$PATH:\" in *\":$GHOSTTY_BIN_DIR:\"*) ;; \
                 *) export PATH=\"$PATH:$GHOSTTY_BIN_DIR\" ;; esac"
            )
        );
        let (argv, _) = start("/usr/bin/fish", true, true, bin, Path::new("/s"));
        assert_eq!(
            argv[4].lines().next(),
            Some(
                "contains -- \"$GHOSTTY_BIN_DIR\" $PATH; or set -gx PATH $PATH \"$GHOSTTY_BIN_DIR\""
            )
        );
    }

    /// The same line, read by the shell it is written for: appended once, however often it runs.
    #[test]
    fn the_commands_line_appends_the_directory_once() {
        let bin = pairs(&[("GHOSTTY_BIN_DIR", "/d/bin")]);
        let (argv, _) = start("/bin/sh", true, true, bin, Path::new("/s"));
        let line = argv[4].lines().next().unwrap();
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{line}\n{line}\nprintf %s \"$PATH\""))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GHOSTTY_BIN_DIR", "/d/bin")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "/usr/bin:/bin:/d/bin");
    }

    /// `env` read any argument containing `=` as a variable, a shell's path included, so the
    /// exec line exports the integration's variables itself and execs the shell by its path.
    #[test]
    fn a_shell_whose_path_has_an_equals_sign_is_still_the_shell_execd() {
        let (argv, _) = start("/opt/a=b/zsh", false, true, Vec::new(), Path::new("/s"));
        assert_eq!(
            argv[3],
            "builtin printf '\\033]7578\\007'\neval \"$ZENO_PANE_COMMAND\"\nbuiltin printf '\\033]7579;%s\\007' \"$?\"\nexport ZDOTDIR='/s/zsh'\nexec '/opt/a=b/zsh' -i"
        );
    }

    #[test]
    fn fish_is_written_to_in_fish() {
        let (argv, _) = start("/usr/bin/fish", false, true, Vec::new(), Path::new(r"/it's\"));
        assert_eq!(
            argv[3],
            "builtin printf '\\033]7578\\007'\neval \"$ZENO_PANE_COMMAND\"\nbuiltin printf '\\033]7579;%s\\007' $status\n\
             set -gx GHOSTTY_SHELL_INTEGRATION_XDG_DIR '/it\\'s\\\\'\n\
             set -gx XDG_DATA_DIRS '/it\\'s\\\\:/usr/local/share:/usr/share'\n\
             exec '/usr/bin/fish' -i"
        );
    }

    /// The same line, read by a real fish: it parses, and the value it exports is the one given.
    /// Skipped where fish is not installed, which a Mac without Homebrew's fish and CI both are.
    #[test]
    fn fish_reads_back_the_value_it_was_given() {
        let data = r"/it's\";
        let (argv, _) = start("/usr/bin/fish", false, true, Vec::new(), Path::new(data));
        let line = &argv[3];
        let fish = |script: &str, check_only: bool| {
            let mut command = std::process::Command::new("fish");
            if check_only {
                command.arg("--no-execute");
            }
            command.arg("-c").arg(script).output()
        };
        let Ok(parsed) = fish(line, true) else {
            eprintln!("fish is not installed here, so its reading of the exec line goes unchecked");
            return;
        };
        assert!(parsed.status.success(), "{}", String::from_utf8_lossy(&parsed.stderr));

        let exports: Vec<&str> = line.lines().filter(|line| line.starts_with("set -gx")).collect();
        let echoed = fish(
            &format!("{}\nprintf '%s' \"$GHOSTTY_SHELL_INTEGRATION_XDG_DIR\"", exports.join("\n")),
            false,
        )
        .expect("fish ran once already");
        assert_eq!(String::from_utf8_lossy(&echoed.stdout), data);
    }
}
