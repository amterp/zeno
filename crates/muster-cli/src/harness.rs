//! Runs adapter commands and renders their answers.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use muster_adapters::catalog::{self, Adapter, Refresh};
use muster_adapters::directory::Helper;
use muster_adapters::install::{InstallContext, PATIENCE, Plan, REFRESH_PATIENCE, extras_beside};
use muster_detect::{DirectoryAdapter, Manifests, Sources};
use serde_json::json;

use crate::Trouble;
use crate::environment::muster_home;

pub mod copies;
mod helpers;
pub mod listing;
mod login;

/// An adapter `muster harness install` can install.
#[derive(Debug, Clone)]
pub enum Installable {
    /// One compiled into Muster, installed from the adapters beside this CLI.
    Compiled(&'static Adapter),
    /// One a harness directory holds: Muster's own or a person's.
    Directory { id: String, found: Box<DirectoryAdapter> },
}

impl Installable {
    /// The word `muster harness install` names it by.
    fn named(&self) -> &str {
        match self {
            Installable::Compiled(adapter) => adapter.dir,
            Installable::Directory { id, .. } => id,
        }
    }

    /// What a person calls it: "OpenCode".
    pub fn name(&self) -> &str {
        match self {
            Installable::Compiled(adapter) => adapter.name,
            Installable::Directory { found, .. } => &found.adapter.name,
        }
    }
}

/// The manifests this CLI can read for itself, every layer a daemon here would load but the
/// app's: those compiled in, the harness directories Muster ships beside it, those synced from the
/// machine an app runs on, a person's harness directories and override files. Not a daemon's:
/// installing an adapter or checking a manifest is about this machine, and needs no daemon.
pub(crate) fn loaded(environment: &BTreeMap<String, String>) -> Manifests {
    load_layers(environment, true)
}

/// [`loaded`] without a person's override files, which hold manifests and never an adapter: what
/// says which adapters are in use, for a command that must not wait on a file it does not need.
pub(crate) fn adapters_loaded(environment: &BTreeMap<String, String>) -> Manifests {
    load_layers(environment, false)
}

fn load_layers(environment: &BTreeMap<String, String>, with_overrides: bool) -> Manifests {
    let shipped = extras(environment, std::env::current_exe().ok())
        .ok()
        .map(|extras| extras.join("harnesses"));
    let home = muster_home(environment).map(PathBuf::from);
    let synced = home.as_deref().map(muster_daemon_proto::install::synced_harnesses);
    let harnesses = home.as_deref().map(|home| home.join("harnesses"));
    let overrides = home.filter(|_| with_overrides).map(|home| home.join("agent-detection"));
    let (manifests, _) = Manifests::load(&Sources {
        shipped: shipped.as_deref(),
        synced: synced.as_deref(),
        harnesses: harnesses.as_deref(),
        overrides: overrides.as_deref(),
        ..Sources::default()
    });
    manifests
}

/// The harness directories a daemon beside this CLI detects with, in [`Sources`]' order.
pub(crate) struct HarnessDirectories {
    pub(crate) shipped: Option<PathBuf>,
    pub(crate) synced: Option<PathBuf>,
    pub(crate) harnesses: Option<PathBuf>,
}

/// Those shipped beside this CLI, read as the daemon reads them rather than through the home's
/// `extras` link [`extras`] prefers, which can name another version's; those synced from
/// another machine; and a person's.
pub(crate) fn detection_harness_directories(
    environment: &BTreeMap<String, String>,
) -> HarnessDirectories {
    let shipped = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .ok()
        .map(|executable| extras_beside(&executable).join("harnesses"));
    let home = muster_home(environment).map(PathBuf::from);
    HarnessDirectories {
        shipped,
        synced: home.as_deref().map(muster_daemon_proto::install::synced_harnesses),
        harnesses: home.map(|home| home.join("harnesses")),
    }
}

/// Every adapter this machine can install, by the word that installs it.
pub fn installable(environment: &BTreeMap<String, String>) -> Vec<Installable> {
    loaded(environment)
        .adapters()
        .into_iter()
        .map(|(id, adapter)| match adapter {
            muster_detect::Adapter::Compiled(compiled) => Installable::Compiled(compiled),
            muster_detect::Adapter::Directory(found) => {
                Installable::Directory { id: id.to_string(), found: Box::new(found.clone()) }
            }
        })
        .collect()
}

/// What a person calls each adapter this machine can install: "Claude Code, Codex and OpenCode".
pub fn display_names(environment: &BTreeMap<String, String>) -> String {
    let names: Vec<String> =
        installable(environment).iter().map(|found| found.name().to_string()).collect();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// The adapter `name` installs: a harness's id or alias, or a compiled adapter's directory.
fn installing(name: &str, environment: &BTreeMap<String, String>) -> Result<Installable, Trouble> {
    let manifests = loaded(environment);
    // A harness's own id first: another harness may claim it as an alias in a higher layer.
    let id = if manifests.adapter_for(name).is_some() {
        Some(name.to_string())
    } else {
        manifests.agent_named(name).map(|agent| agent.id().to_string())
    };
    let found = id
        .as_deref()
        .and_then(|id| manifests.adapter_for(id).map(|adapter| (id, adapter)))
        .map(|(id, adapter)| match adapter {
            muster_detect::Adapter::Compiled(compiled) => Installable::Compiled(compiled),
            muster_detect::Adapter::Directory(found) => {
                Installable::Directory { id: id.to_string(), found: Box::new(found.clone()) }
            }
        })
        .or_else(|| catalog::named(name).map(Installable::Compiled));
    found.ok_or_else(|| {
        let known: Vec<String> =
            installable(environment).iter().map(|found| found.named().to_string()).collect();
        Trouble::Refused(format!(
            "Muster has no adapter for {name:?}, so there is nothing to install. It has one for \
             {}; every other harness is read off its screen (`muster docs harnesses`), and a \
             harness directory with an adapter.toml in ~/.muster/harnesses/ adds one \
             (`muster harness list` shows each harness's adapter).",
            known.join(", ")
        ))
    })
}

/// Where this machine's adapters are. A bundle's own first, since its path outlives an update;
/// then `$MUSTER_HOME/extras` where an install put a link there, as Muster's install on an SSH
/// machine does, so that a path handed to a harness outlives the version it came with; otherwise
/// beside this executable. The link comes after a bundle because an SSH install also makes it on
/// a Mac with an app of its own, which may be another version.
pub fn extras(
    environment: &BTreeMap<String, String>,
    executable: Option<PathBuf>,
) -> Result<PathBuf, Trouble> {
    let executable = executable.and_then(|path| path.canonicalize().ok());
    let beside = executable.as_deref().map(extras_beside);
    if let Some(bundled) = beside
        .as_ref()
        .filter(|extras| extras.ends_with("Contents/Resources/extras") && extras.is_dir())
    {
        return Ok(bundled.clone());
    }
    if let Some(linked) = muster_home(environment).map(|home| Path::new(&home).join("extras"))
        && linked.is_dir()
    {
        return Ok(linked);
    }
    match beside {
        Some(extras) if extras.is_dir() => Ok(extras),
        _ => Err(Trouble::Refused(format!(
            "this muster{} has no adapters beside it, so there is nothing to install from. The \
             muster in Muster.app carries them, and so does one Muster installed on an SSH \
             machine; from a source checkout, the adapters are its `extras/`, and \
             `muster docs harnesses` has the commands to run against it.",
            executable.map(|path| format!(" at {}", path.display())).unwrap_or_default()
        ))),
    }
}

/// Installs the adapter `name` names, or with `dry_run` prints what that would run.
pub fn install(
    name: &str,
    dry_run: bool,
    json: bool,
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> Result<(), Trouble> {
    let installable = installing(name, environment)?;
    if let Installable::Directory { id, found } = &installable
        && let Some(helper) = found.adapter.helper(&found.directory, Helper::Install)
    {
        return helpers::install(id, found, &helper, dry_run, json, environment, out, errors);
    }
    let display = installable.name().to_string();
    let (plan, failure, from): (Plan, String, (&str, PathBuf)) = match &installable {
        Installable::Compiled(adapter) => {
            let extras = extras(environment, std::env::current_exe().ok())?;
            let home = muster_home(environment).map(PathBuf::from);
            let context =
                InstallContext { extras: &extras, environment, muster_home: home.as_deref() };
            let plan = (adapter.install)(&context, dry_run, &mut |words, limit| {
                run(environment, words, limit)
            });
            (plan, adapter.install_failure.to_string(), ("extras", extras))
        }
        Installable::Directory { found, .. } => {
            let plan = found.adapter.plan(&found.directory);
            let failure = found.adapter.failure_line(&found.directory);
            let failure = failure.map(|line| format!(" {line}")).unwrap_or_default();
            (plan, failure, ("directory", found.directory.clone()))
        }
    };
    let printed = |out: &mut dyn Write, ran: bool| {
        let _ = if json {
            let mut answer = json!({
                "harness": installable.named(),
                "commands": plan.printed(),
                "ran": ran,
                "then": plan.then,
            });
            answer[from.0] = from.1.display().to_string().into();
            writeln!(out, "{answer}")
        } else if !dry_run {
            writeln!(out, "{}", plan.then.join("\n"))
        } else {
            // Commented, so the whole answer pastes into a shell and runs only the commands.
            let then: Vec<String> = plan.then.iter().map(|line| format!("# {line}")).collect();
            writeln!(
                out,
                "{}",
                plan.printed().into_iter().chain(then).collect::<Vec<_>>().join("\n")
            )
        };
    };
    if dry_run || plan.commands.is_empty() {
        printed(out, false);
        return Ok(());
    }
    for (done, step) in plan.commands.iter().enumerate() {
        let command = &step.words;
        if !json {
            let _ = writeln!(out, "$ {}", step.line());
        }
        let left = || plan.printed()[done..].join("\n  ");
        let ran = run(environment, command, PATIENCE)
            .map_err(|error| {
                Trouble::Refused(format!(
                    "`{}` could not be run ({error}), so {display}'s adapter is not installed. \
                     Install {display} or put it on this PATH, then run:\n  {}",
                    command[0],
                    left()
                ))
            })?
            .ok_or_else(|| {
                Trouble::Refused(format!(
                    "`{}` had not finished after {}s and was stopped, so {display}'s adapter \
                     may be only partly installed. A harness asking a question on its terminal, \
                     or waiting on the network, holds a command this long; run what is left \
                     yourself, where you can see it:\n  {}",
                    step.line(),
                    PATIENCE.as_secs(),
                    left()
                ))
            })?;
        let _ = if json { errors.write_all(&ran.stdout) } else { out.write_all(&ran.stdout) };
        let said = String::from_utf8_lossy(&ran.stderr);
        if let Some((_, meaning)) =
            step.done_if_said.filter(|(text, _)| !ran.status.success() && said.contains(text))
        {
            let _ = if json { writeln!(errors, "{meaning}") } else { writeln!(out, "{meaning}") };
            continue;
        }
        let _ = errors.write_all(&ran.stderr);
        if !ran.status.success() {
            return Err(Trouble::Refused(format!(
                "`{}` failed ({}), so installing {display}'s adapter stopped there; what it said is above.{failure} Then run what is left:\n  {}",
                step.line(),
                ran.status,
                left()
            )));
        }
    }
    printed(out, true);
    if let Installable::Directory { id, found } = &installable {
        // Written down for the window to read; a failed check leaves nothing to say there.
        let _ = helpers::check(id, found, environment);
    }
    Ok(())
}

/// An adapter `muster harness refresh` can refresh.
enum Refreshable {
    Compiled(&'static Adapter, &'static Refresh),
    Directory { id: String, found: Box<DirectoryAdapter> },
}

impl Refreshable {
    fn of(installable: Installable) -> Option<Refreshable> {
        match installable {
            Installable::Compiled(adapter) => {
                adapter.refresh.as_ref().map(|refresh| Refreshable::Compiled(adapter, refresh))
            }
            Installable::Directory { id, found } => found
                .adapter
                .helper(&found.directory, Helper::Refresh)
                .map(|_| Refreshable::Directory { id, found }),
        }
    }

    fn named(&self) -> &str {
        match self {
            Refreshable::Compiled(adapter, _) => adapter.dir,
            Refreshable::Directory { id, .. } => id,
        }
    }
}

/// Refreshes the adapter `harness` names, or with none every adapter this machine can refresh,
/// where the harness's copy differs from this Muster's.
pub fn refresh(
    harness: Option<&str>,
    login: bool,
    json: bool,
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> Result<(), Trouble> {
    let login_environment;
    let environment = if login {
        login_environment = login::environment(environment).map_err(|reason| {
            Trouble::Refused(format!(
                "{reason}, so no adapter was refreshed. Run `muster harness refresh {}` from a \
                 terminal.",
                harness.unwrap_or("--all")
            ))
        })?;
        &login_environment
    } else {
        environment
    };
    let refreshable = || installable(environment).into_iter().filter_map(Refreshable::of);
    let targets: Vec<Refreshable> = match harness {
        None => refreshable().collect(),
        Some(name) => {
            let found = installing(name, environment).ok().and_then(Refreshable::of);
            vec![found.ok_or_else(|| {
                let known: Vec<String> = refreshable().map(|r| r.named().to_string()).collect();
                Trouble::Refused(format!(
                    "Muster has no adapter for {name:?} that it can refresh: only an adapter whose \
                     harness keeps a copy of it refreshes. It can refresh {}; `muster harness \
                     install <harness>` installs any adapter again.",
                    if known.is_empty() { "none here".to_string() } else { known.join(", ") }
                ))
            })?]
        }
    };
    let mut answers = Vec::new();
    let mut failed = 0;
    for target in &targets {
        let outcome = match target {
            Refreshable::Compiled(_, refresh) => refresh_compiled(refresh, environment),
            Refreshable::Directory { id, found } => helpers::refresh(id, found, environment),
        };
        match outcome {
            Ok(said) if json => answers.push(json!({"harness": target.named(), "outcome": said})),
            Ok(said) => {
                let _ = writeln!(out, "{said}");
            }
            Err(reason) if harness.is_some() => return Err(Trouble::Refused(reason)),
            Err(reason) => {
                failed += 1;
                let _ = if json {
                    answers.push(json!({"harness": target.named(), "error": reason}));
                    Ok(())
                } else {
                    writeln!(errors, "muster: {reason}")
                };
            }
        }
    }
    if json {
        let _ = match (harness, answers.as_slice()) {
            (Some(_), [only]) => writeln!(out, "{only}"),
            _ => writeln!(out, "{}", serde_json::Value::Array(answers)),
        };
    }
    if failed > 0 {
        return Err(Trouble::Refused(format!(
            "{failed} of {} adapters could not be refreshed; {} what each said.",
            targets.len(),
            if json { "the answer has" } else { "the lines above say" }
        )));
    }
    Ok(())
}

/// Refreshes an adapter compiled into Muster through its own Rust, saying what happened.
fn refresh_compiled(
    refresh: &Refresh,
    environment: &BTreeMap<String, String>,
) -> Result<String, String> {
    let extras = match extras(environment, std::env::current_exe().ok()) {
        Ok(extras) => extras,
        Err(Trouble::Refused(reason)) => return Err(reason),
        Err(other) => return Err(format!("{other:?}")),
    };
    let home = muster_home(environment).map(PathBuf::from);
    let context = InstallContext { extras: &extras, environment, muster_home: home.as_deref() };
    let mut said = Vec::new();
    (refresh.run)(&context, &mut said, &mut |words, limit| run(environment, words, limit))?;
    Ok(String::from_utf8_lossy(&said).trim().to_string())
}

/// What a window says of the copies harnesses keep of their adapters on this machine: those
/// compiled in, checked here, and those in harness directories, as their last check found them.
pub fn stale_copies(environment: &BTreeMap<String, String>) -> Vec<copies::Stale> {
    let mut stale = Vec::new();
    if let Ok(extras) = extras(environment, std::env::current_exe().ok()) {
        let home = muster_home(environment).map(PathBuf::from);
        let context = InstallContext { extras: &extras, environment, muster_home: home.as_deref() };
        stale.extend(catalog::adapters().filter_map(|(id, adapter)| {
            let copy = adapter.copy?;
            (copy.differs)(&context).then(|| copies::Stale {
                harness: id.to_string(),
                warning: copy.warning.to_string(),
                state: "differs",
            })
        }));
    }
    if let Some(home) = muster_home(environment) {
        // Loaded only once a check is found, so a window with none reads no harness directory.
        let directories = std::cell::OnceCell::new();
        stale.extend(copies::stale(Path::new(&home), |id| {
            directories
                .get_or_init(|| {
                    installable(environment)
                        .into_iter()
                        .filter_map(|found| match found {
                            // One that no longer checks its copy has nothing a check can say.
                            Installable::Directory { id, found }
                                if found
                                    .adapter
                                    .helper(&found.directory, Helper::Differs)
                                    .is_some() =>
                            {
                                Some((id, found.directory))
                            }
                            _ => None,
                        })
                        .collect::<BTreeMap<_, _>>()
                })
                .get(id)
                .cloned()
        }));
    }
    stale
}

/// A line for each adapter whose harness keeps a copy of it, saying how to bring that copy up to
/// date: what somebody replacing Muster needs to hear.
pub fn copy_reminders(environment: &BTreeMap<String, String>) -> String {
    installable(environment)
        .iter()
        .filter_map(|found| match found {
            Installable::Compiled(adapter) => Some(adapter.copy?.install_reminder.to_string()),
            Installable::Directory { id, found } => {
                found.adapter.helper(&found.directory, Helper::Differs)?;
                Some(format!(
                    "{} keeps its own copy of Muster's adapter: muster harness refresh {id}.",
                    found.adapter.name
                ))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(
    environment: &BTreeMap<String, String>,
    words: &[String],
    limit: Duration,
) -> io::Result<Option<Output>> {
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]).env_clear().envs(environment);
    run_within(&mut command, limit)
}

/// Runs `command` to its end and says what it printed, or stops it and says nothing once it has
/// run for `limit`.
fn run_within(command: &mut Command, limit: Duration) -> io::Result<Option<Output>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = send.send(bytes);
        });
        receive
    };
    let stdout = drain(child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
    let stderr = drain(child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
    let began = Instant::now();
    let mut status = None;
    let mut output = None;
    let mut errors = None;
    loop {
        if status.is_none() {
            status = child.try_wait()?;
        }
        if output.is_none() {
            output = stdout.try_recv().ok();
        }
        if errors.is_none() {
            errors = stderr.try_recv().ok();
        }
        if let (Some(status), Some(stdout), Some(stderr)) = (status, &output, &errors) {
            return Ok(Some(Output { status, stdout: stdout.clone(), stderr: stderr.clone() }));
        }
        if began.elapsed() >= limit {
            // A harness can leave a child holding its pipes even after the harness itself exits.
            // Stop the group and never wait for pipe-reader threads past the deadline.
            stop_group(&mut child);
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How long [`stop_group`] keeps signalling a group that still has members.
const GROUP_STOP_LIMIT: Duration = Duration::from_secs(1);

/// Kills `child`, which leads a process group of its own, and every process in that group.
fn stop_group(child: &mut std::process::Child) {
    let group = i32::try_from(child.id()).ok();
    if let Some(group) = group {
        // SAFETY: the child created its own process group; this signals only that group.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
    let Some(group) = group else { return };
    // On macOS a process a member was forking when the signal went out can join the group after
    // the signal was delivered to it, and live on. Signal again, from outside the group, until
    // no member is left.
    let began = Instant::now();
    while began.elapsed() < GROUP_STOP_LIMIT {
        // SAFETY: as above; a failure (ESRCH) means the group is empty.
        if unsafe { libc::kill(-group, libc::SIGKILL) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_does_not_wait_for_a_child_holding_the_output_pipes() {
        let began = Instant::now();
        let ran = run_within(
            Command::new("/bin/sh").args(["-c", "/bin/sleep 10 & wait"]),
            Duration::from_millis(100),
        );
        assert!(ran.unwrap().is_none());
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "the child's pipes held the timeout open"
        );
    }

    #[test]
    fn every_process_a_stopped_command_started_is_stopped_too() {
        let leader = std::env::temp_dir().join(format!("muster-forks-{}.pid", std::process::id()));
        let script = format!(
            "echo $$ > '{}'; i=0; while [ $i -lt 100 ]; do /bin/sleep 30 & i=$((i+1)); done; wait",
            leader.display()
        );
        let ran =
            run_within(Command::new("/bin/sh").args(["-c", &script]), Duration::from_millis(100));
        assert!(ran.unwrap().is_none());
        let group: i32 = std::fs::read_to_string(&leader).unwrap().trim().parse().unwrap();
        let _ = std::fs::remove_file(&leader);
        let began = Instant::now();
        // SAFETY: signal 0 only asks whether the group has a member.
        while unsafe { libc::kill(-group, 0) } == 0 {
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "a process the command started outlived it"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_command_that_does_not_finish_in_time_is_stopped() {
        let began = Instant::now();
        let ran = run_within(
            Command::new("/bin/sh").args(["-c", "sleep 30"]),
            Duration::from_millis(200),
        );
        assert!(ran.unwrap().is_none());
        assert!(began.elapsed() < Duration::from_secs(5), "it was stopped, not waited for");
        let said =
            run_within(Command::new("/bin/sh").args(["-c", "echo hi; echo there >&2"]), PATIENCE);
        let said = said.unwrap().expect("it finished");
        assert_eq!(
            (said.stdout.as_slice(), said.stderr.as_slice()),
            (&b"hi\n"[..], &b"there\n"[..])
        );
    }
}
