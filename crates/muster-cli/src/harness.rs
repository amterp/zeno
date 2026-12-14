//! Runs adapter commands and renders their answers.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use muster_adapters::directory::Helper;
use muster_adapters::install::extras_beside;
use muster_detect::{DirectoryAdapter, Manifests, Source, Sources};
use serde_json::json;

use crate::Trouble;
use crate::environment::muster_home;

pub mod copies;
mod helpers;
pub mod listing;
mod login;

/// How long one of an adapter's `install.run` commands may take.
const PATIENCE: Duration = Duration::from_mins(2);
/// How long reading the login shell's environment may take.
const LOGIN_PATIENCE: Duration = Duration::from_secs(10);

/// An adapter `muster harness install` can install: the one a harness directory holds, Muster's
/// own or a person's.
#[derive(Debug, Clone)]
pub struct Installable {
    /// The harness's id, the word `muster harness install` names it by.
    id: String,
    found: Box<DirectoryAdapter>,
}

impl Installable {
    fn new(id: &str, found: &DirectoryAdapter) -> Installable {
        Installable { id: id.to_string(), found: Box::new(found.clone()) }
    }

    /// What a person calls it: "OpenCode".
    pub fn name(&self) -> &str {
        self.found.name()
    }

    fn helper(&self, helper: Helper) -> Option<PathBuf> {
        self.found.adapter.helper(&self.found.directory, helper)
    }
}

/// The manifests this CLI can read for itself, every layer a daemon here would load but the
/// app's: those compiled in, the harness directories Muster ships beside it, those synced from the
/// machine an app runs on, a person's harness directories and override files. Not a daemon's:
/// installing an adapter or checking a manifest is about this machine, and needs no daemon.
pub(crate) fn loaded(environment: &BTreeMap<String, String>) -> Manifests {
    loading(environment, Manifests::load)
}

/// [`loaded`], with the harness directory at `path` read as though a person had put it among
/// their harness directories.
pub(crate) fn loaded_with_directory(
    environment: &BTreeMap<String, String>,
    path: &Path,
    harness: muster_detect::HarnessDirectory,
) -> Manifests {
    loading(environment, |sources| Manifests::load_with_directory(sources, path, harness))
}

/// [`loaded`], with the harness directories in `directory` read as this machine's package
/// `name` at `label`, in place of any installed under that name and in the place detection
/// gives it: synced packages below this machine's own, and those in name order.
pub(crate) fn loaded_with_package(
    environment: &BTreeMap<String, String>,
    name: &str,
    label: String,
    directory: PathBuf,
    replaces: &[String],
) -> Manifests {
    let home = muster_home(environment).map(PathBuf::from);
    let synced = home.as_deref().map(muster_daemon_proto::install::synced_packages);
    let own = home.as_deref().map(muster_core::packages::root);
    let named = |label: &str| label.split_once('@').map_or(label, |(name, _)| name).to_string();
    let mut mine = muster_core::packages::harness_directories(&[own.as_deref()]);
    mine.retain(|found| named(&found.label) != name);
    mine.push(muster_core::packages::HarnessLayer {
        label,
        directory,
        replaces: replaces.to_vec(),
    });
    mine.sort_by_key(|found| named(&found.label));
    let packages: Vec<_> = muster_core::packages::harness_directories(&[synced.as_deref()])
        .into_iter()
        .chain(mine)
        .map(|layer| muster_detect::PackageHarnesses {
            package: layer.label,
            directory: layer.directory,
            replaces: layer.replaces,
        })
        .collect();
    loading_packages(environment, |found| *found = packages, Manifests::load)
}

/// The ids and aliases of Muster's own harnesses, built in and shipped beside this CLI: those a
/// package replaces only where `[packages.<name>] replaces` lists them.
pub(crate) fn own_harness_names(environment: &BTreeMap<String, String>) -> Vec<String> {
    let shipped = extras(environment, std::env::current_exe().ok())
        .ok()
        .map(|extras| extras.join("harnesses"));
    let (manifests, _) =
        Manifests::load(&Sources { shipped: shipped.as_deref(), ..Sources::default() });
    manifests
        .listing()
        .into_iter()
        .flat_map(|listed| std::iter::once(listed.agent.id().to_string()).chain(listed.aliases))
        .collect()
}

fn loading(
    environment: &BTreeMap<String, String>,
    load: impl FnOnce(&Sources<'_>) -> (Manifests, Vec<muster_detect::Warning>),
) -> Manifests {
    loading_packages(environment, |_| {}, load)
}

fn loading_packages(
    environment: &BTreeMap<String, String>,
    adjust: impl FnOnce(&mut Vec<muster_detect::PackageHarnesses>),
    load: impl FnOnce(&Sources<'_>) -> (Manifests, Vec<muster_detect::Warning>),
) -> Manifests {
    let shipped = extras(environment, std::env::current_exe().ok())
        .ok()
        .map(|extras| extras.join("harnesses"));
    let home = muster_home(environment).map(PathBuf::from);
    let synced = home.as_deref().map(muster_daemon_proto::install::synced_harnesses);
    let harnesses = home.as_deref().map(|home| home.join("harnesses"));
    let mut packages = package_harnesses(home.as_deref());
    adjust(&mut packages);
    let overrides = home.map(|home| home.join("agent-detection"));
    let (manifests, _) = load(&Sources {
        shipped: shipped.as_deref(),
        packages: &packages,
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
    pub(crate) packages: Vec<muster_detect::PackageHarnesses>,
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
        packages: package_harnesses(home.as_deref()),
        synced: home.as_deref().map(muster_daemon_proto::install::synced_harnesses),
        harnesses: home.map(|home| home.join("harnesses")),
    }
}

/// The harness directories of the packages synced to this machine and of its own, as a daemon
/// here reads them.
fn package_harnesses(home: Option<&Path>) -> Vec<muster_detect::PackageHarnesses> {
    let own = home.map(muster_core::packages::root);
    let synced = home.map(muster_daemon_proto::install::synced_packages);
    muster_core::packages::harness_directories(&[synced.as_deref(), own.as_deref()])
        .into_iter()
        .map(|layer| muster_detect::PackageHarnesses {
            package: layer.label,
            directory: layer.directory,
            replaces: layer.replaces,
        })
        .collect()
}

/// Every adapter this machine can install, by the word that installs it.
pub fn installable(environment: &BTreeMap<String, String>) -> Vec<Installable> {
    loaded(environment)
        .adapters()
        .into_iter()
        .map(|(id, found)| Installable::new(id, found))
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

/// The adapter `name` installs: a harness's id or alias.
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
        .and_then(|id| manifests.adapter_for(id).map(|found| Installable::new(id, found)));
    found.ok_or_else(|| {
        let known: Vec<String> =
            installable(environment).into_iter().map(|found| found.id).collect();
        if known.is_empty()
            && let Err(missing) = extras(environment, std::env::current_exe().ok())
        {
            return missing;
        }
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
    let Installable { id, found } = &installable;
    if let Some(helper) = installable.helper(Helper::Install) {
        return helpers::install(id, found, &helper, dry_run, json, environment, out, errors);
    }
    let display = installable.name().to_string();
    let plan = found.adapter.plan(&found.directory);
    let failure = found.adapter.failure_line(&found.directory);
    let failure = failure.map(|line| format!(" {line}")).unwrap_or_default();
    let printed = |out: &mut dyn Write, ran: bool| {
        let _ = if json {
            let answer = json!({
                "harness": id,
                "commands": plan.printed(),
                "ran": ran,
                "then": plan.then,
                "directory": found.directory.display().to_string(),
            });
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
    // Written down for the window to read; a failed check leaves nothing to say there.
    let _ = helpers::check(id, found, environment, copies::By::Person);
    Ok(())
}

/// Which adapters `muster harness refresh` refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refreshing {
    /// The one a harness names, asked for by a person.
    One(String),
    /// Every one this machine can refresh, asked for by a person.
    All,
    /// What the app runs at launch, asking nobody: only the adapters a person has installed or
    /// refreshed from the harness directory in use now, and never a package's or a synced one's.
    Launch,
}

/// Refreshes the adapters `refreshing` names, where the harness's copy differs from this
/// Muster's.
pub fn refresh(
    refreshing: &Refreshing,
    login: bool,
    json: bool,
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> Result<(), Trouble> {
    let harness = match refreshing {
        Refreshing::One(name) => Some(name.as_str()),
        Refreshing::All | Refreshing::Launch => None,
    };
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
    // Only an adapter whose harness keeps a copy of it refreshes.
    let refreshes = |found: &Installable| found.helper(Helper::Refresh).is_some();
    let refreshable = || installable(environment).into_iter().filter(refreshes);
    let mut answers = Vec::new();
    let by =
        if *refreshing == Refreshing::Launch { copies::By::Launch } else { copies::By::Person };
    let targets: Vec<Installable> = match harness {
        None if by == copies::By::Launch => {
            let (granted, left_out) = granted_at_launch(refreshable(), environment);
            for (found, reason) in left_out {
                let _ = if json {
                    answers.push(json!({"harness": found.id, "skipped": reason}));
                    Ok(())
                } else {
                    writeln!(
                        out,
                        "{}'s adapter was not refreshed at launch: {reason}. `muster harness \
                         refresh {}` refreshes it.",
                        found.name(),
                        found.id
                    )
                };
            }
            granted
        }
        None => refreshable().collect(),
        Some(name) => {
            let found = installing(name, environment).ok().filter(refreshes);
            vec![found.ok_or_else(|| {
                let known: Vec<String> = refreshable().map(|found| found.id).collect();
                Trouble::Refused(format!(
                    "Muster has no adapter for {name:?} that it can refresh: only an adapter whose \
                     harness keeps a copy of it refreshes. It can refresh {}; `muster harness \
                     install <harness>` installs any adapter again.",
                    if known.is_empty() { "none here".to_string() } else { known.join(", ") }
                ))
            })?]
        }
    };
    let mut failed = 0;
    for Installable { id, found } in &targets {
        match helpers::refresh(id, found, environment, by) {
            Ok(said) if json => answers.push(json!({"harness": id, "outcome": said})),
            Ok(said) => {
                let _ = writeln!(out, "{said}");
            }
            Err(reason) if harness.is_some() => return Err(Trouble::Refused(reason)),
            Err(reason) => {
                failed += 1;
                let _ = if json {
                    answers.push(json!({"harness": id, "error": reason}));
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

/// Splits `refreshable` into the adapters launch may refresh and, of the rest whose harness has a
/// copy installed, each with why launch left it alone. Launch runs a directory's helpers only
/// where a person's own install or refresh ran them from that same directory, and never a
/// package's or a synced directory's, which arrived without anyone on this machine reading them.
/// Both are judged with links followed, so a directory of yours that links into a package is a
/// package's, and one whose link now leads elsewhere is not the directory that was granted.
fn granted_at_launch(
    refreshable: impl Iterator<Item = Installable>,
    environment: &BTreeMap<String, String>,
) -> (Vec<Installable>, Vec<(Installable, String)>) {
    let home = muster_home(environment).map(PathBuf::from);
    let unread: Vec<PathBuf> = home
        .iter()
        .flat_map(|home| {
            [
                muster_core::packages::root(home),
                muster_daemon_proto::install::synced_harnesses(home),
                muster_daemon_proto::install::synced_packages(home),
            ]
        })
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    let mut granted = Vec::new();
    let mut left_out = Vec::new();
    for found in refreshable {
        let record = home.as_deref().and_then(|home| copies::read(home, &found.id));
        let resolved = found.found.directory.canonicalize().ok();
        let arrived = resolved
            .as_deref()
            .is_some_and(|resolved| unread.iter().any(|root| resolved.starts_with(root)));
        let reason = match &found.found.source {
            Source::Package { .. } => "a package's helpers run only when you run them".to_string(),
            Source::Synced(_) => {
                "helpers synced from another machine run only when you run them".to_string()
            }
            _ if arrived => format!(
                "{} leads into a package or a synced directory, whose helpers run only when you \
                 run them",
                found.found.directory.display()
            ),
            Source::Shipped(_) | Source::Directory(_)
                if resolved.is_some()
                    && record.as_ref().and_then(|record| record.granted_directory.as_deref())
                        == resolved.as_deref() =>
            {
                granted.push(found);
                continue;
            }
            _ => format!(
                "no install or refresh of yours has run its helpers from {}",
                found.found.directory.display()
            ),
        };
        if record.is_some_and(|record| record.copy != copies::Copy::None) {
            left_out.push((found, reason));
        }
    }
    (granted, left_out)
}

/// How long a window waits for this machine's daemon to say which adapters it loaded: the
/// window's own answer is what `muster window` is for, and a slow daemon must not hold it up.
const PUBLISHED_PATIENCE: Duration = Duration::from_millis(500);

/// What a window says of the copies harnesses keep of their adapters on this machine, as their
/// last check found them, against the adapters this machine's daemon loaded. Nothing, when the
/// daemon is too old to say which, or does not answer.
pub fn stale_copies(environment: &BTreeMap<String, String>) -> Vec<copies::Stale> {
    let Some(home) = muster_home(environment) else { return Vec::new() };
    copies::stale(Path::new(&home), || {
        let Some(socket) = crate::daemon::socket(environment) else { return BTreeMap::new() };
        // On a thread, so that the patience covers connecting too: a daemon slow to greet would
        // otherwise hold the window up for as long as a greeting may take.
        let (found, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = found.send(published(&socket));
        });
        heard.recv_timeout(PUBLISHED_PATIENCE).unwrap_or_default()
    })
}

/// The adapters the daemon at `socket` loaded for the harnesses that keep a copy of theirs, by
/// harness.
fn published(socket: &Path) -> BTreeMap<String, copies::Published> {
    use muster_daemon_proto::{self as daemon_proto, ConnectionKind};
    let Ok((stream, welcome)) = crate::daemon::connect_welcomed(socket, ConnectionKind::Control)
    else {
        return BTreeMap::new();
    };
    let says = daemon_proto::version::too_old(
        crate::daemon::OURS,
        welcome.protocol.as_ref(),
        daemon_proto::version::ADAPTER_REVISIONS,
        "say which revision of each adapter it loaded",
        "compared",
    )
    .is_none();
    if !says {
        return BTreeMap::new();
    }
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(daemon_proto::session_request::Request::ReadHarnesses(
            daemon_proto::session_request::ReadHarnesses {},
        )),
    });
    let Ok(answer) =
        crate::windowless::answered_within(stream, socket, service, PUBLISHED_PATIENCE)
    else {
        return BTreeMap::new();
    };
    let Some(daemon_proto::answer::Detail::Harnesses(harnesses)) = answer.detail else {
        return BTreeMap::new();
    };
    harnesses
        .manifests
        .into_iter()
        .filter(|manifest| !manifest.adapter_revision.is_empty())
        .map(|manifest| {
            let published = copies::Published {
                directory: manifest.adapter_directory.into(),
                revision: manifest.adapter_revision,
            };
            (manifest.id, published)
        })
        .collect()
}

/// A line for each adapter whose harness keeps a copy of it, saying how to bring that copy up to
/// date: what somebody replacing Muster needs to hear.
pub fn copy_reminders(environment: &BTreeMap<String, String>) -> String {
    installable(environment)
        .iter()
        .filter(|found| found.helper(Helper::Differs).is_some())
        .map(|found| {
            format!(
                "{} keeps its own copy of Muster's adapter: muster harness refresh {}.",
                found.name(),
                found.id
            )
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
    run_or_stop(command, limit, kill_group)
}

/// [`run_within`], stopping the command's process group with `kill_group`.
fn run_or_stop(
    command: &mut Command,
    limit: Duration,
    kill_group: impl FnMut(i32) -> bool,
) -> io::Result<Option<Output>> {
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
    let mut output = None;
    let mut errors = None;
    loop {
        if output.is_none() {
            output = stdout.try_recv().ok();
        }
        if errors.is_none() {
            errors = stderr.try_recv().ok();
        }
        // Asked last, because an answer reaps the child, and `stop_group` needs it unreaped.
        if let (Some(stdout), Some(stderr)) = (&output, &errors)
            && let Some(status) = child.try_wait()?
        {
            return Ok(Some(Output { status, stdout: stdout.clone(), stderr: stderr.clone() }));
        }
        if began.elapsed() >= limit {
            // A harness can leave a child holding its pipes even after the harness itself exits.
            // Stop the group and never wait for pipe-reader threads past the deadline.
            stop_group(&mut child, kill_group);
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How long [`stop_group`] keeps signaling a group that still has members.
const GROUP_STOP_LIMIT: Duration = Duration::from_secs(1);

/// Kills `child`, which leads a process group of its own, and every process in that group.
///
/// `child` must not have been reaped yet. Until it is, no other group can be given its number, so
/// it is reaped here only after the last signal.
fn stop_group(child: &mut std::process::Child, mut kill_group: impl FnMut(i32) -> bool) {
    if let Ok(group) = i32::try_from(child.id()) {
        let began = Instant::now();
        let mut look_again = Duration::from_millis(1);
        // On macOS a process a member was forking when the signal went out can join the group
        // after the signal was delivered to it, and live on, so signal until no member is left.
        // Linux has no such gap, and goes on taking signals for a group whose only member is a
        // leader waiting to be reaped.
        while kill_group(group) && cfg!(target_os = "macos") && began.elapsed() < GROUP_STOP_LIMIT {
            std::thread::sleep(look_again);
            look_again = (look_again * 2).min(Duration::from_millis(10));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Sends SIGKILL to `group`, and says whether there was a process to take it.
fn kill_group(group: i32) -> bool {
    // SAFETY: killpg with a positive group id signals that group and nothing else.
    unsafe { libc::killpg(group, libc::SIGKILL) == 0 }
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

    /// Sends what [`kill_group`] does, having checked that the group's leader is not reaped.
    fn kill_group_of_an_unreaped_leader(group: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists, as one not yet reaped does.
        let unreaped = unsafe { libc::kill(group, 0) } == 0;
        assert!(unreaped, "another group could have taken the number by now");
        kill_group(group)
    }

    #[test]
    fn a_group_whose_leader_has_already_exited_is_signaled_before_the_leader_is_reaped() {
        let mut signals = 0;
        let ran = run_or_stop(
            Command::new("/bin/sh").args(["-c", "/bin/sleep 30 &"]),
            Duration::from_millis(300),
            |group| {
                signals += 1;
                kill_group_of_an_unreaped_leader(group)
            },
        );
        assert!(ran.unwrap().is_none(), "the sleep held the pipes");
        assert!(signals > 0);
    }

    /// The first signal reaches the leader alone, as on macOS while the leader is forking.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_the_first_signal_missed_is_signaled_before_the_leader_is_reaped() {
        let mut stopped = None;
        let ran = run_or_stop(
            Command::new("/bin/sh").args(["-c", "/bin/sleep 30 & wait"]),
            Duration::from_millis(300),
            |group| {
                if stopped.replace(group).is_none() {
                    // SAFETY: a positive pid signals that process only, which this test started.
                    return unsafe { libc::kill(group, libc::SIGKILL) == 0 };
                }
                kill_group_of_an_unreaped_leader(group)
            },
        );
        assert!(ran.unwrap().is_none());
        // SAFETY: signal 0 only asks whether the group has a member.
        let left = unsafe { libc::killpg(stopped.expect("it was signaled"), 0) } == 0;
        assert!(!left, "the process the first signal missed outlived the command");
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
