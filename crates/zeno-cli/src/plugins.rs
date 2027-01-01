//! `zeno plugin`: the plugins each daemon runs, asked of the daemons themselves, and a plugin's
//! files checked or tested here, by the runtime a daemon would load them into.
//!
//! The daemons asked are every one the window this runs in is attached to, so a laptop and a
//! devenv answer together. With no window, or with `--no-window`, this machine's daemon answers
//! alone.

mod commands;
mod logs;
mod show;
pub(crate) use commands::{command, command_catalog, root_help};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zeno_core::diagnostics::clock;
use zeno_daemon_proto::{self as daemon_proto, ConnectionKind};
use zeno_lua::loader::PluginSource;

use crate::args::{ActionTask, PluginSort, PluginTask};
use crate::render::NAME;
use crate::{Trouble, daemon, dial, relay, windowless};

/// How long the window gets to say which daemons it is attached to before this machine's daemon
/// is asked alone.
pub(crate) const WINDOW_PATIENCE: Duration = Duration::from_secs(5);

/// Exits 0 when the plugin loads, its tests pass, or the daemons answered, and 1 otherwise.
pub(crate) fn run(
    task: &PluginTask,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let path = match task {
        PluginTask::Check(path) | PluginTask::Test { path, .. } => path,
        PluginTask::Logs(asked) => {
            return match selected_targets(asked.daemon.as_deref(), socket, no_window, environment) {
                Ok(targets) => logs::run(asked, targets, json, out, errors),
                Err(trouble) => crate::report(&trouble, json, errors),
            };
        }
        PluginTask::Show { name, daemon } => {
            let shown = selected_targets(daemon.as_deref(), socket, no_window, environment)
                .and_then(|targets| show::run(name, &targets, json, out));
            return match shown {
                Ok(()) => 0,
                Err(trouble) => crate::report(&trouble, json, errors),
            };
        }
        PluginTask::Reload { name, all } => {
            let asked = crate::reload::Headless {
                all: *all,
                json,
                schedules: false,
                only: name.as_deref(),
            };
            return match crate::reload::headless(environment, &asked) {
                Ok(text) => {
                    if !text.is_empty() {
                        let _ = writeln!(out, "{text}");
                    }
                    0
                }
                Err(trouble) => crate::report(&trouble, json, errors),
            };
        }
        asked => {
            return match of_daemons(asked, socket, no_window, environment, json, out) {
                Ok(()) => 0,
                Err(trouble) => crate::report(&trouble, json, errors),
            };
        }
    };
    let source = match PluginSource::from_path(path) {
        Ok(source) => source,
        Err(error) => return crate::report(&Trouble::Refused(error.to_string()), json, errors),
    };
    let (passed, text, document) = if let PluginTask::Test { tests, .. } = task {
        let report = match tested(&source, path, tests) {
            Ok(report) => report,
            Err(error) => return crate::report(&Trouble::Refused(error.to_string()), json, errors),
        };
        (report.passed(), report.render(), report.to_json())
    } else {
        let checked = zeno_lua::check::check(&source);
        (checked.ok(), checked.render(), checked.to_json())
    };
    let _ = if json { writeln!(out, "{document}") } else { write!(out, "{text}") };
    i32::from(!passed)
}

/// The plugin's tests run: the files given, or else its `tests/*.lua`, which for the `user`
/// plugin are the ones beside its `init.lua`.
fn tested(
    source: &PluginSource,
    path: &Path,
    tests: &[PathBuf],
) -> Result<zeno_lua::testing::Report, zeno_lua::loader::LoadError> {
    if !tests.is_empty() {
        let files = zeno_lua::loader::read_test_files(tests)?;
        let files: Vec<(&str, &str)> =
            files.iter().map(|(name, text)| (name.as_str(), text.as_str())).collect();
        let given = tests.iter().map(|test| test.display().to_string()).collect::<Vec<_>>();
        return Ok(zeno_lua::testing::run_files(source, &files, given.join(", ")));
    }
    let mut report = zeno_lua::testing::run(source);
    if source.layer == zeno_lua::loader::Layer::User {
        let init = if path.is_dir() { path.join("init.lua") } else { path.to_path_buf() };
        report.looked = format!("tests/*.lua beside {}", init.display());
    }
    Ok(report)
}

/// A daemon to ask, and what to call its machine.
pub(crate) struct Target {
    pub(crate) machine: String,
    pub(crate) socket: PathBuf,
    relay: Option<(relay::Window, String)>,
}

impl Target {
    fn on(
        machine: &zeno_proto::Machine,
        far: Option<&zeno_proto::Machine>,
        window_socket: &str,
        environment: &BTreeMap<String, String>,
    ) -> Result<Self, Trouble> {
        let (socket, relay) = match far {
            Some(own) if own.daemon_id == machine.daemon_id => {
                (daemon::socket_or_refusal(environment)?, None)
            }
            Some(_) => (
                PathBuf::from(&machine.socket),
                Some((relay::Window::new(window_socket, environment), machine.daemon_id.clone())),
            ),
            None => (PathBuf::from(&machine.socket), None),
        };
        Ok(Self {
            machine: if machine.host.is_empty() {
                "this machine".into()
            } else {
                machine.host.clone()
            },
            socket,
            relay,
        })
    }

    fn local(environment: &BTreeMap<String, String>) -> Result<Self, Trouble> {
        Ok(Self::direct("this machine".to_string(), daemon::socket_or_refusal(environment)?))
    }

    pub(crate) fn direct(machine: String, socket: PathBuf) -> Self {
        Self { machine, socket, relay: None }
    }

    /// Whether the pane this runs in can be this daemon's. An app named with `--socket` may be
    /// another Zeno, whose daemon has no such pane.
    pub(crate) fn may_hold_caller(
        &self,
        named: Option<&str>,
        environment: &BTreeMap<String, String>,
    ) -> bool {
        named.is_none()
            || environment.get(daemon::SOCKET).is_some_and(|own| Path::new(own) == self.socket)
    }

    fn connect(
        &self,
        patience: Duration,
    ) -> Result<(std::os::unix::net::UnixStream, daemon_proto::Welcome), Trouble> {
        if let Some((window, id)) = &self.relay {
            use zeno_proto::relay_daemon_control::Target;
            window.connect(Target::PluginDaemonId(id.clone()), patience)
        } else {
            daemon::connect_welcomed(&self.socket, ConnectionKind::Control)
        }
    }
}

/// The daemons the window this runs in is attached to, or this machine's when no window says. A
/// Zeno named with `--socket` is asked for its own, and is refused rather than passed over.
fn targets(
    named: Option<&str>,
    environment: &BTreeMap<String, String>,
) -> Result<Vec<Target>, Trouble> {
    use zeno_proto::response::Payload;
    let window = match dial::ask_routed(&crate::read_window(), named, environment, WINDOW_PATIENCE)
    {
        Err(trouble) if named.is_some() || matches!(trouble, Trouble::Refused(_)) => {
            return Err(trouble);
        }
        window => window,
    };
    if let Ok((socket, zeno_proto::Response { payload: Some(Payload::Window(window)) })) = window {
        let far = dial::far_pane(&window, environment);
        let targets: Vec<_> = window
            .daemons
            .iter()
            .filter(|machine| !machine.socket.is_empty())
            .map(|machine| Target::on(machine, far, &socket, environment))
            .collect::<Result<_, _>>()?;
        if !targets.is_empty() {
            return Ok(targets);
        }
    }
    if let Some(socket) = named {
        return Err(Trouble::Refused(format!("the Zeno at {socket} is attached to no daemon")));
    }
    Ok(vec![Target::local(environment)?])
}

fn selected_targets(
    daemon: Option<&str>,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Vec<Target>, Trouble> {
    if daemon.is_some() || no_window {
        return resolve_daemon(daemon, socket, no_window, environment).map(|one| vec![one]);
    }
    targets(socket, environment)
}

/// How long `zeno window` waits on every daemon's plugins together.
const TROUBLE_PATIENCE: Duration = Duration::from_millis(500);

// Scoped compaction first shipped before the daemon ran plugins.
const SCOPED_COMPACTION_MINOR: u32 = 14;

/// Adds plugin problems and compaction compatibility notices within [`TROUBLE_PATIENCE`].
pub(crate) fn inspect_window(
    window: &zeno_proto::Window,
    socket: Option<&str>,
    environment: &BTreeMap<String, String>,
    local: &mut crate::render::Local,
) {
    inspect_window_within(window, socket, environment, local, TROUBLE_PATIENCE);
}

fn inspect_window_within(
    window: &zeno_proto::Window,
    socket: Option<&str>,
    environment: &BTreeMap<String, String>,
    local: &mut crate::render::Local,
    patience: Duration,
) {
    let deadline = Instant::now() + patience;
    let (found, heard) = mpsc::channel();
    let far = socket.and_then(|_| dial::far_pane(window, environment));
    for machine in window.daemons.iter().filter(|machine| !machine.socket.is_empty()) {
        let Ok(target) = Target::on(machine, far, socket.unwrap_or_default(), environment) else {
            continue;
        };
        let (socket, found) = (machine.socket.clone(), found.clone());
        // A thread each, since a socket's own timeout starts again at every read: a daemon that
        // stalls part way through is left to it.
        std::thread::spawn(move || {
            if let Ok((stream, welcome)) = target.connect(patience) {
                let protocol = welcome.protocol;
                let plugins = if protocol
                    .is_some_and(|version| version.minor < daemon_proto::version::PLUGINS)
                {
                    Vec::new()
                } else {
                    troubled_at(stream, &target.socket, patience)
                };
                let _ = found.send((socket, protocol, plugins));
            }
        });
    }
    drop(found);
    let mut old = BTreeSet::new();
    while let Ok((socket, protocol, plugins)) =
        heard.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        if protocol.is_some_and(|version| version.minor < SCOPED_COMPACTION_MINOR) {
            old.insert(socket.clone());
        }
        if !plugins.is_empty() {
            local.troubled_plugins.insert(socket, plugins);
        }
    }
    if !old.is_empty() && scoped_compaction_config(environment).unwrap_or(false) {
        local.daemons_without_scoped_compaction = old;
    }
}

fn scoped_compaction_config(environment: &BTreeMap<String, String>) -> Option<bool> {
    let path = crate::config_check::this_installs(environment)?;
    let home = crate::environment::zeno_home(environment).map(PathBuf::from);
    let config = crate::reload::read_config(&path, home.as_deref(), environment).ok()?;
    let settings: Value = serde_json::from_str(&config.panes.plugin_settings).ok()?;
    let has =
        |compaction: &Value, keys: &[&str]| keys.iter().any(|key| compaction.get(*key).is_some());
    let scoped = |compaction: &Value| {
        has(compaction, &["compact_at", "compact_at_tokens", "nudge_at", "nudge_at_tokens"])
    };
    Some(
        has(&settings["plugins"]["compaction"], &["nudge_at", "nudge_at_tokens"])
            || settings["harness"].as_object().is_some_and(|harnesses| {
                harnesses.values().any(|plugins| scoped(&plugins["compaction"]))
            })
            || settings["directory"].as_array().is_some_and(|directories| {
                directories.iter().any(|block| scoped(&block["plugins"]["compaction"]))
            }),
    )
}

fn troubled_at(
    stream: std::os::unix::net::UnixStream,
    socket: &Path,
    patience: Duration,
) -> Vec<crate::render::TroubledPlugin> {
    use daemon_proto::PluginHealth as H;
    let request = daemon_proto::session_request::Request::ListPlugins(
        daemon_proto::session_request::ListPlugins {},
    );
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(request),
    });
    let Ok(answer) = windowless::answered_within(stream, socket, service, patience) else {
        return Vec::new();
    };
    let Some(daemon_proto::answer::Detail::Plugins(plugins)) = answer.detail else {
        return Vec::new();
    };
    plugins
        .plugins
        .iter()
        .filter(|report| matches!(report.health(), H::Failed | H::Stopped | H::Degraded))
        .map(|report| crate::render::TroubledPlugin {
            name: report.name.clone(),
            health: match report.health() {
                H::Failed => "failed",
                H::Stopped => "stopped",
                _ => "degraded",
            }
            .to_string(),
            problem: report.problem.clone(),
            built_in: report.source() == daemon_proto::PluginSourceKind::Builtin,
        })
        .collect()
}

fn ask(
    target: &Target,
    request: daemon_proto::session_request::Request,
) -> Result<daemon_proto::Answer, Trouble> {
    ask_since(target, request, daemon_proto::version::PLUGINS, "run plugins")
}

/// [`ask`], of a daemon that speaks protocol minor `since` or later, which does `what`.
fn ask_since(
    target: &Target,
    request: daemon_proto::session_request::Request,
    since: u32,
    what: &str,
) -> Result<daemon_proto::Answer, Trouble> {
    use daemon_proto::session_request::Request as S;

    let (stream, welcome) = target.connect(WINDOW_PATIENCE)?;
    let named = format!("the zeno-daemon on {}", target.machine);
    if let Some(refused) =
        daemon_proto::version::too_old(&named, welcome.protocol.as_ref(), since, what, "asked")
    {
        return Err(Trouble::Refused(refused));
    }
    let runs_handler = matches!(request, S::RunPluginAction(_) | S::RunPluginCommand(_));
    let service = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(request),
    });
    if runs_handler {
        windowless::answered_within(
            stream,
            &target.socket,
            service,
            daemon_proto::PLUGIN_RUN_PATIENCE,
        )
    } else {
        windowless::answered(stream, &target.socket, service)
    }
}

fn request_of(task: &PluginTask) -> daemon_proto::session_request::Request {
    use daemon_proto::session_request::{self as asked, Request as S};
    match task {
        PluginTask::List | PluginTask::Status { name: None, .. } => {
            S::ListPlugins(asked::ListPlugins {})
        }
        PluginTask::Status { name: Some(name), .. } => {
            S::PluginStatus(asked::PluginStatus { name: name.clone() })
        }
        PluginTask::Disable { name, all_user } => S::DisablePlugin(asked::DisablePlugin {
            name: name.clone().unwrap_or_default(),
            all_user: *all_user,
        }),
        PluginTask::Enable(name) => S::EnablePlugin(asked::EnablePlugin { name: name.clone() }),
        PluginTask::Forget(name) => S::ForgetPlugin(asked::ForgetPlugin { name: name.clone() }),
        PluginTask::Stop { name, all_ephemeral, .. } => S::StopPlugin(asked::StopPlugin {
            name: name.clone().unwrap_or_default(),
            all_ephemeral: *all_ephemeral,
        }),
        PluginTask::Check(_)
        | PluginTask::Show { .. }
        | PluginTask::Test { .. }
        | PluginTask::Logs(_)
        | PluginTask::Reload { .. } => {
            unreachable!("answered elsewhere")
        }
    }
}

/// One daemon's answer: the plugins it reported, or why it could not.
struct Answered {
    target: Target,
    reports: Result<Vec<daemon_proto::PluginReport>, Trouble>,
    /// Who sent the plugins it runs, when it said; empty when nothing was pushed to it.
    pushed_by: String,
}

fn of_daemons(
    task: &PluginTask,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let request = request_of(task);
    let selected = match task {
        PluginTask::Stop { daemon, .. } => daemon.as_deref(),
        _ => None,
    };
    let mut enable_failed = false;
    let mut answers: Vec<_> = selected_targets(selected, socket, no_window, environment)?
        .into_iter()
        .map(|target| {
            let answer = match task {
                PluginTask::Stop { .. } => ask_since(
                    &target,
                    request.clone(),
                    daemon_proto::version::LUA_SCRIPTS,
                    "stop ephemeral plugins",
                ),
                _ => ask(&target, request.clone()),
            };
            let pushed_by = match &answer {
                Ok(daemon_proto::Answer {
                    detail: Some(daemon_proto::answer::Detail::Plugins(plugins)),
                    ..
                }) => plugins.pushed_by.clone(),
                _ => String::new(),
            };
            let absent = answer
                .as_ref()
                .is_ok_and(|answer| answer.outcome() == daemon_proto::Outcome::NotThere);
            let reports = answer.and_then(|answer| reports_in(task, answer));
            enable_failed |= matches!(task, PluginTask::Enable(_)) && reports.is_err() && !absent;
            (Answered { target, reports, pushed_by }, absent)
        })
        .collect();
    if matches!(task, PluginTask::Stop { name: Some(_), daemon: None, .. })
        && answers.iter().any(|(answer, _)| answer.reports.is_ok())
    {
        answers.retain(|(_, absent)| !absent);
    }
    let answers: Vec<_> = answers.into_iter().map(|(answer, _)| answer).collect();
    // A plugin named is on some daemons and not others; nowhere at all is the failure.
    if enable_failed || answers.iter().all(|answered| answered.reports.is_err()) {
        return Err(all_failed(answers));
    }
    let text = if json { said_json(task, &answers).to_string() } else { said(task, &answers) };
    let _ = writeln!(out, "{}", text.trim_end());
    Ok(())
}

fn reports_in(
    task: &PluginTask,
    answer: daemon_proto::Answer,
) -> Result<Vec<daemon_proto::PluginReport>, Trouble> {
    use daemon_proto::answer::Detail;
    match answer.outcome() {
        daemon_proto::Outcome::Done | daemon_proto::Outcome::AlreadySo => {}
        _ => return Err(Trouble::Refused(answer.reason)),
    }
    match answer.detail {
        Some(Detail::Plugins(plugins)) if !plugins.running => Err(Trouble::Unanswered(
            "the daemon has not started its plugins yet, which it does as it begins to serve. \
             Ask again in a moment."
                .to_string(),
        )),
        Some(Detail::Plugins(mut plugins)) => {
            if let PluginTask::Enable(name) = task
                && let Some(failed) = plugins.plugins.iter().find(|report| {
                    report.name == *name
                        && matches!(
                            report.health(),
                            daemon_proto::PluginHealth::Failed
                                | daemon_proto::PluginHealth::NotLoaded
                        )
                })
            {
                return Err(Trouble::Refused(format!("plugin {name}: {}", failed.problem)));
            }
            if let PluginTask::Status { sort: Some(sort), .. } = task {
                plugins.plugins.sort_by_key(|plugin| {
                    Reverse(match sort {
                        PluginSort::Cpu => plugin.cpu_us_total,
                        PluginSort::Errors => plugin.errors_total,
                        PluginSort::Memory => plugin.memory_peak_bytes,
                    })
                });
            }
            Ok(plugins.plugins)
        }
        Some(Detail::PluginStatus(report)) => Ok(vec![report]),
        _ if matches!(task, PluginTask::Forget(_)) => Ok(Vec::new()),
        other => Err(Trouble::Refused(format!(
            "the daemon answered with {other:?} rather than its plugins. That is a bug in the \
             daemon."
        ))),
    }
}

/// Why no daemon answered, each named when there were several.
fn all_failed(mut answers: Vec<Answered>) -> Trouble {
    if answers.len() == 1 {
        let only = answers.remove(0);
        return only.reports.err().unwrap_or_else(|| Trouble::Refused(String::new()));
    }
    let said: Vec<String> = answers
        .iter()
        .filter_map(|answered| {
            let trouble = answered.reports.as_ref().err()?;
            Some(format!("{}: {}", answered.target.machine, trouble.detail()))
        })
        .collect();
    Trouble::Refused(said.join("\n"))
}

fn source(report: &daemon_proto::PluginReport) -> String {
    match report.source() {
        daemon_proto::PluginSourceKind::Package if !report.package.is_empty() => {
            format!("from the package {}", report.package)
        }
        daemon_proto::PluginSourceKind::Builtin => "built in".into(),
        daemon_proto::PluginSourceKind::Package => "from a package".into(),
        daemon_proto::PluginSourceKind::Local => "local".into(),
        daemon_proto::PluginSourceKind::User => "init.lua".into(),
        daemon_proto::PluginSourceKind::Ephemeral => "ephemeral".into(),
        daemon_proto::PluginSourceKind::Unspecified => "from a newer Zeno".into(),
    }
}

fn health(report: &daemon_proto::PluginReport) -> &'static str {
    match report.health() {
        daemon_proto::PluginHealth::Running => "running",
        daemon_proto::PluginHealth::Degraded => "degraded",
        daemon_proto::PluginHealth::Stopped => "stopped",
        daemon_proto::PluginHealth::Failed => "failed",
        daemon_proto::PluginHealth::NotLoaded => "not loaded",
        daemon_proto::PluginHealth::Disabled => "disabled",
        daemon_proto::PluginHealth::Shadowed => "shadowed",
        daemon_proto::PluginHealth::Unspecified => "unknown",
    }
}

fn bytes(count: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let count_f = count as f64;
    match count {
        0..1024 => format!("{count} B"),
        1024..1_048_576 => format!("{:.1} KiB", count_f / 1024.0),
        _ => format!("{:.1} MiB", count_f / 1_048_576.0),
    }
}

fn plural(count: u32, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

fn said(task: &PluginTask, answers: &[Answered]) -> String {
    let headed = answers.len() > 1;
    let mut lines = Vec::new();
    for answered in answers {
        if headed {
            lines.push(format!(
                "{}{}{}",
                NAME.render(),
                answered.target.machine,
                NAME.render_reset()
            ));
        }
        let indent = if headed { "  " } else { "" };
        let reports = match &answered.reports {
            Ok(reports) => reports,
            Err(trouble) => {
                lines.push(format!("{indent}{}", trouble.detail()));
                continue;
            }
        };
        match task {
            PluginTask::Forget(name) => lines.push(format!("{indent}Forgot what `{name}` stored.")),
            PluginTask::List
            | PluginTask::Disable { .. }
            | PluginTask::Enable(_)
            | PluginTask::Stop { .. } => {
                if reports.is_empty() {
                    lines.push(format!("{indent}No plugins."));
                }
                let width = reports.iter().map(|report| report.name.len()).max().unwrap_or(0);
                for report in reports {
                    lines.push(format!("{indent}{}", listed(report, width)));
                }
            }
            PluginTask::Status { name, .. } => {
                if name.is_none() && !answered.pushed_by.is_empty() {
                    lines.push(format!("{indent}Pushed by {}.", answered.pushed_by));
                }
                if reports.is_empty() {
                    lines.push(format!("{indent}No plugins."));
                }
                for report in reports {
                    for line in detailed(report) {
                        lines.push(format!("{indent}{line}"));
                    }
                }
            }
            PluginTask::Check(_)
            | PluginTask::Show { .. }
            | PluginTask::Test { .. }
            | PluginTask::Logs(_)
            | PluginTask::Reload { .. } => {}
        }
    }
    lines.join("\n")
}

fn listed(report: &daemon_proto::PluginReport, width: usize) -> String {
    let mut said = vec![health(report).to_string(), source(report)];
    if !report.version.is_empty() {
        said.insert(1, report.version.clone());
    }
    if report.shadows() != daemon_proto::PluginSourceKind::Unspecified {
        said.push(format!("replaces the {} copy", source_kind_word(report.shadows())));
    }
    said.extend(lifetime(report));
    if !report.summary.is_empty() {
        said.push(report.summary.clone());
    }
    let problem =
        if report.problem.is_empty() { String::new() } else { format!("\n  {}", report.problem) };
    let (name, reset) = (NAME.render(), NAME.render_reset());
    format!("{name}{:width$}{reset}  {}{problem}", report.name, said.join(" · "))
}

/// When an ephemeral plugin ends, in the words a list gives it.
pub(crate) fn lifetime(report: &daemon_proto::PluginReport) -> Vec<String> {
    let mut said = Vec::new();
    if !report.owner_pane.is_empty() {
        said.push(format!("until pane {} closes for good", report.owner_pane));
    }
    if let Some(expires_at_ms) = report.expires_at_ms {
        said.push(format!("for another {}", time_left(expires_at_ms.saturating_sub(now_ms()))));
    }
    said
}

fn now_ms() -> u64 {
    u64::try_from(clock::wall_clock_millis()).unwrap_or(0)
}

/// A time still to pass, to the nearest of its largest unit: a plugin given four hours a moment
/// ago has `4h` left, not `3h`.
fn time_left(left_ms: u64) -> String {
    let seconds = left_ms.div_ceil(1000);
    match seconds {
        0..90 => format!("{seconds}s"),
        90..5400 => format!("{}m", (seconds + 30) / 60),
        _ => format!("{}h", (seconds + 1800) / 3600),
    }
}

fn source_kind_word(kind: daemon_proto::PluginSourceKind) -> &'static str {
    match kind {
        daemon_proto::PluginSourceKind::Builtin => "built-in",
        daemon_proto::PluginSourceKind::Package => "package",
        daemon_proto::PluginSourceKind::Local => "local",
        daemon_proto::PluginSourceKind::User => "init.lua",
        daemon_proto::PluginSourceKind::Ephemeral => "ephemeral",
        daemon_proto::PluginSourceKind::Unspecified => "other",
    }
}

fn detailed(report: &daemon_proto::PluginReport) -> Vec<String> {
    let mut lines = vec![listed(report, 0)];
    let loaded = matches!(
        report.health(),
        daemon_proto::PluginHealth::Running | daemon_proto::PluginHealth::Degraded
    );
    if loaded {
        lines.push(format!(
            "  {}, {}, {}, {} · {} of memory · {} stored",
            plural(report.listeners, "listener"),
            plural(report.timers, "timer"),
            plural(report.actions, "action"),
            plural(report.commands, "command"),
            bytes(report.memory_bytes),
            bytes(report.store_bytes),
        ));
        let remembered = plural(report.operations, "operation");
        if report.operations_forgotten > 0 {
            lines.push(format!(
                "  {remembered} remembered, {} forgotten to make room: a call under one of those \
                 names acts again",
                report.operations_forgotten
            ));
        } else if report.operations > 0 {
            lines.push(format!("  {remembered} remembered"));
        }
        if report.spawn_total > 0 {
            lines.push(format!(
                "  {} active spawns out of {} · {} lines delivered · {} dropped",
                report.spawn_active,
                report.spawn_total,
                report.spawn_lines_delivered,
                report.spawn_lines_dropped,
            ));
        }
    }
    if report.memory_peak_bytes > 0 || report.invocations_total > 0 || report.exec_total > 0 {
        diagnostic_lines(report, &mut lines);
    }
    for intent in &report.pending_intents {
        let mut line = format!(
            "  pending {} #{} ({})",
            intent.intent,
            intent.submission,
            printable(&intent.operation)
        );
        if let Some(pane) = &intent.pane {
            line.push_str(" about ");
            line.push_str(pane);
        }
        let reason = match intent.reason.as_str() {
            "waiting_for_prompt" => "waiting for the pane's prompt",
            "waiting_for_conversation_home" => "waiting for the conversation's home daemon",
            "waiting_for_daemon" => "waiting for the daemon",
            other => other,
        };
        line.push_str(" · ");
        line.push_str(reason);
        if let Some(daemon) = &intent.daemon {
            line.push(' ');
            line.push_str(daemon);
        }
        lines.push(line);
    }
    for command in &report.shadowed_commands {
        lines.push(format!("  shadowed command: {command}"));
    }
    for handler in &report.disabled {
        lines.push(format!(
            "  stopped: {} at {}, after {} failures. Last error: {}",
            printable(&handler.handler),
            handler.at,
            handler.failures,
            printable(&handler.last_error)
        ));
    }
    lines
}

fn diagnostic_lines(report: &daemon_proto::PluginReport, lines: &mut Vec<String>) {
    let now_ms = now_ms();
    lines.extend([
        format!(
            "  handler steps {} · errors {} · breaker trips {} · slow {}",
            report.invocations_total,
            report.errors_total,
            report.breaker_trips_total,
            report.slow_handlers_total,
        ),
        format!(
            "  CPU {} µs total, {} µs max · peak memory {}",
            report.cpu_us_total,
            report.cpu_us_max,
            bytes(report.memory_peak_bytes),
        ),
        format!(
            "  exec {} active, {} admitted, {} failed, {} timed out · slowest {} ms",
            report.exec_active,
            report.exec_total,
            report.exec_failed,
            report.exec_timed_out,
            report.exec_slowest_ms,
        ),
        format!("  intents {} called, {} refused", report.intents_called, report.intents_refused),
    ]);
    for error in &report.recent_errors {
        lines.push(format!(
            "  error at {} · {} · {}",
            local_time(error.at_ms, now_ms, zeno_lua::host::system_utc_offset_s),
            printable(&error.handler),
            printable(&error.message),
        ));
        lines.extend(
            error.traceback.lines().map(|line| format!("    {}", printable(line.trim_start()))),
        );
    }
}

/// A plugin's words as they are, but with each control character escaped, since a terminal would
/// act on one.
pub(crate) fn printable(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut shown, character| {
        if character.is_control() {
            shown.extend(character.escape_debug());
        } else {
            shown.push(character);
        }
        shown
    })
}

/// A moment by this machine's clock: the time, after the date when that is not today's.
fn local_time(at_ms: u64, now_ms: u64, utc_offset_s: impl Fn(u64) -> i32) -> String {
    let local = |ms: u64| {
        i64::try_from(ms).unwrap_or(i64::MAX).saturating_add(i64::from(utc_offset_s(ms)) * 1000)
    };
    let (at, now) = (clock::format_date_time(local(at_ms)), clock::format_date_time(local(now_ms)));
    match (at.split_once(' '), now.split_once(' ')) {
        (Some((day, time)), Some((today, _))) if day == today => time.to_string(),
        _ => at,
    }
}

fn said_json(task: &PluginTask, answers: &[Answered]) -> Value {
    let mut plugins = Vec::new();
    let mut pushes = Vec::new();
    let mut failed = Vec::new();
    for answered in answers {
        let (machine, socket) =
            (&answered.target.machine, answered.target.socket.display().to_string());
        match &answered.reports {
            Ok(reports) => {
                plugins.extend(reports.iter().map(|report| {
                    let mut json = report_json(report, machine, &socket);
                    if matches!(task, PluginTask::Status { .. }) {
                        add_diagnostics_json(report, &mut json);
                    }
                    json
                }));
                if !answered.pushed_by.is_empty() {
                    pushes.push(json!({
                        "machine": machine, "daemon": socket, "pushed_by": answered.pushed_by,
                    }));
                }
            }
            Err(trouble) => failed.push(json!({
                "machine": machine, "daemon": socket, "error": trouble.detail(),
            })),
        }
    }
    let mut document = json!({ "plugins": plugins, "pushes": pushes, "failed": failed });
    if let PluginTask::Forget(name) = task {
        document = json!({ "forgot": name, "failed": failed });
    }
    document
}

fn add_diagnostics_json(report: &daemon_proto::PluginReport, value: &mut Value) {
    let error = |error: &daemon_proto::PluginRecentError| {
        json!({
            "at_ms": error.at_ms,
            "handler": error.handler,
            "message": error.message,
            "traceback": error.traceback,
        })
    };
    let object = value.as_object_mut().expect("a plugin report is a JSON object");
    let intents: Vec<_> = report
        .pending_intents
        .iter()
        .map(|intent| {
            json!({
                "operation": intent.operation,
                "intent": intent.intent,
                "submission": intent.submission,
                "pane": intent.pane,
                "reason": intent.reason,
                "daemon": intent.daemon,
            })
        })
        .collect();
    object.extend([
        ("invocations_total".into(), report.invocations_total.into()),
        ("errors_total".into(), report.errors_total.into()),
        ("breaker_trips_total".into(), report.breaker_trips_total.into()),
        ("slow_handlers_total".into(), report.slow_handlers_total.into()),
        ("cpu_us_total".into(), report.cpu_us_total.into()),
        ("cpu_us_max".into(), report.cpu_us_max.into()),
        ("memory_peak_bytes".into(), report.memory_peak_bytes.into()),
        ("exec_active".into(), report.exec_active.into()),
        ("exec_total".into(), report.exec_total.into()),
        ("exec_failed".into(), report.exec_failed.into()),
        ("exec_timed_out".into(), report.exec_timed_out.into()),
        ("exec_slowest_ms".into(), report.exec_slowest_ms.into()),
        ("intents_called".into(), report.intents_called.into()),
        ("intents_refused".into(), report.intents_refused.into()),
        ("pending_intents".into(), Value::Array(intents)),
        ("recent_errors".into(), Value::Array(report.recent_errors.iter().map(error).collect())),
    ]);
}

fn report_json(report: &daemon_proto::PluginReport, machine: &str, socket: &str) -> Value {
    let shadows = report.shadows();
    json!({
        "machine": machine,
        "daemon": socket,
        "name": report.name,
        "version": report.version,
        "summary": report.summary,
        "source": source_kind_word(report.source()),
        "package": (!report.package.is_empty()).then_some(&report.package),
        "health": health(report),
        "problem": (!report.problem.is_empty()).then_some(&report.problem),
        "shadows": (shadows != daemon_proto::PluginSourceKind::Unspecified)
            .then(|| source_kind_word(shadows)),
        "listeners": report.listeners,
        "timers": report.timers,
        "actions": report.actions,
        "commands": report.commands,
        "shadowed_commands": report.shadowed_commands,
        "memory_bytes": report.memory_bytes,
        "store_bytes": report.store_bytes,
        "operations": report.operations,
        "operations_forgotten": report.operations_forgotten,
        "spawn_active": report.spawn_active,
        "spawn_total": report.spawn_total,
        "spawn_lines_delivered": report.spawn_lines_delivered,
        "spawn_lines_dropped": report.spawn_lines_dropped,
        "owner_pane": (!report.owner_pane.is_empty()).then_some(&report.owner_pane),
        "expires_at_ms": report.expires_at_ms,
        "disabled": report.disabled.iter().map(|handler| json!({
            "handler": handler.handler,
            "at": handler.at,
            "failures": handler.failures,
            "last_error": handler.last_error,
        })).collect::<Vec<_>>(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn action(
    task: &ActionTask,
    socket: Option<&str>,
    no_window: bool,
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
    json_mode: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    match task {
        ActionTask::List => match list_actions(socket, no_window, environment) {
            Ok(actions) if json_mode => {
                let rows: Vec<_> = actions
                    .iter()
                    .map(|spec| {
                        json!({
                            "id": spec.id,
                            "title": spec.title,
                            "daemon": (!spec.daemon_id.is_empty()).then_some(&spec.daemon_id),
                            "takes_pane": spec.takes_pane,
                            "needs_window": spec.needs_window,
                        })
                    })
                    .collect();
                let _ = writeln!(out, "{}", json!({ "actions": rows }));
                0
            }
            Ok(actions) => {
                for spec in actions {
                    if spec.daemon_id.is_empty() {
                        let _ = writeln!(out, "{}  {}", spec.id, spec.title);
                    } else {
                        let _ = writeln!(out, "{}  {}  ({})", spec.id, spec.title, spec.daemon_id);
                    }
                }
                0
            }
            Err(trouble) => crate::report(&trouble, json_mode, errors),
        },
        ActionTask::Run { action, pane, daemon, arguments } => run_action_task(
            action,
            pane.as_deref(),
            daemon.as_deref(),
            arguments,
            socket,
            no_window,
            here,
            environment,
            json_mode,
            out,
            errors,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_action_task(
    action: &str,
    pane: Option<&str>,
    daemon: Option<&str>,
    arguments: &[String],
    socket: Option<&str>,
    no_window: bool,
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
    json_mode: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let mut args = match values_by_name(arguments).map_err(Trouble::Refused) {
        Ok(args) => args,
        Err(trouble) => return crate::report(&trouble, json_mode, errors),
    };
    if action.starts_with("core.") {
        if no_window {
            return crate::report(
                &Trouble::Refused(format!("needs_window: {action} requires an open Zeno window")),
                json_mode,
                errors,
            );
        }
        let request = zeno_proto::Request {
            payload: Some(zeno_proto::request::Payload::RunAction(zeno_proto::RunAction {
                action: action.to_string(),
                args_json: Value::Object(args).to_string(),
                pane: pane.unwrap_or_default().to_string(),
                daemon_id: daemon.unwrap_or_default().to_string(),
                ..zeno_proto::RunAction::default()
            })),
            from_pane: environment.get("ZENO_PANE").cloned().unwrap_or_default(),
            ..zeno_proto::Request::default()
        };
        return match dial::ask_within(&request, socket, environment, WINDOW_PATIENCE) {
            Ok(zeno_proto::Response {
                payload: Some(zeno_proto::response::Payload::Failure(f)),
            }) => crate::report(&Trouble::Refused(f.reason), json_mode, errors),
            Ok(zeno_proto::Response {
                payload: Some(zeno_proto::response::Payload::Unanswered(u)),
            }) => crate::report(&Trouble::Unanswered(u.reason), json_mode, errors),
            Ok(response) => {
                let text = core_action_output(response.payload);
                if json_mode {
                    let _ = writeln!(
                        out,
                        "{}",
                        json!({ "stdout": text, "stderr": "", "exit": 0, "json": null })
                    );
                } else if !text.is_empty() {
                    let _ = writeln!(out, "{}", text.trim_end_matches('\n'));
                }
                0
            }
            Err(Trouble::NoWindow { .. }) if socket.is_none() => crate::report(
                &Trouble::Refused(format!("needs_window: {action} requires an open Zeno window")),
                json_mode,
                errors,
            ),
            Err(trouble) => crate::report(&trouble, json_mode, errors),
        };
    }
    let target = match action_daemon(action, daemon, socket, no_window, environment) {
        Ok(target) => target,
        Err(trouble) => return crate::report(&trouble, json_mode, errors),
    };
    if !args.is_empty() {
        let declared = declared_args(&target, action);
        let named = dial::environment_asked(socket, no_window, environment)
            .and_then(|asked| crate::pane_type::name_files(&mut args, &declared, here, &asked));
        if let Err(trouble) = named {
            return crate::report(&trouble, json_mode, errors);
        }
    }
    let args_json = Value::Object(args).to_string();
    let caller_pane = if target.relay.is_none() && target.may_hold_caller(socket, environment) {
        environment.get("ZENO_PANE").cloned().filter(|pane| !pane.is_empty())
    } else {
        None
    };
    match daemon_run_action(&target, action, pane.map(str::to_string), caller_pane, args_json) {
        Ok(outcome) => {
            if json_mode {
                let value = outcome
                    .json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<Value>(json).ok());
                let _ = writeln!(
                    out,
                    "{}",
                    json!({
                        "stdout": outcome.stdout,
                        "stderr": outcome.stderr,
                        "exit": outcome.exit,
                        "json": value,
                    })
                );
            } else {
                if !outcome.stdout.is_empty() {
                    let _ = writeln!(out, "{}", outcome.stdout.trim_end_matches('\n'));
                }
                if !outcome.stderr.is_empty() {
                    let _ = writeln!(errors, "{}", outcome.stderr.trim_end_matches('\n'));
                }
            }
            outcome.exit
        }
        Err(trouble) => crate::report(&trouble, json_mode, errors),
    }
}

/// What `action` declares that it takes. Empty when the daemon does not say, which leaves the words as
/// they were typed for it to judge.
fn declared_args(target: &Target, action: &str) -> Vec<zeno_api::TypeParam> {
    let list = daemon_proto::ListPluginActions {};
    let answer = ask(target, daemon_proto::session_request::Request::ListPluginActions(list));
    let Ok(Some(daemon_proto::answer::Detail::PluginActions(listed))) =
        answer.map(|answer| answer.detail)
    else {
        return Vec::new();
    };
    let spec = listed.actions.into_iter().find(|spec| spec.id == action);
    let args = spec.map_or_else(Vec::new, |spec| spec.args);
    args.into_iter()
        .map(|arg| zeno_api::TypeParam { name: arg.name, r#type: arg.r#type, ..Default::default() })
        .collect()
}

fn core_action_output(payload: Option<zeno_proto::response::Payload>) -> String {
    match payload {
        Some(zeno_proto::response::Payload::Ok(ok)) => ok.note,
        Some(zeno_proto::response::Payload::Made(made)) => {
            if made.callsign.is_empty() {
                made.pane_id
            } else {
                made.callsign
            }
        }
        Some(zeno_proto::response::Payload::Asking(went)) => went.pane_id,
        Some(zeno_proto::response::Payload::Went(went)) => went.pane_id,
        _ => String::new(),
    }
}

/// `NAME=VALUE` words as a JSON object of strings, which the daemon reads as what is declared. A
/// name given again makes a list of its values.
pub(crate) fn values_by_name(
    arguments: &[String],
) -> Result<serde_json::Map<String, Value>, String> {
    let mut args = serde_json::Map::new();
    for argument in arguments {
        let (name, value) = argument
            .split_once('=')
            .filter(|(name, _)| !name.is_empty())
            .ok_or_else(|| format!("an argument needs NAME=VALUE: {argument}"))?;
        let value = Value::String(value.to_string());
        match args.get_mut(name) {
            None => {
                args.insert(name.to_string(), value);
            }
            Some(Value::Array(values)) => values.push(value),
            Some(first) => *first = Value::Array(vec![first.take(), value]),
        }
    }
    Ok(args)
}

fn list_actions(
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Vec<zeno_proto::CatalogAction>, Trouble> {
    if !no_window && let Some((_, actions)) = window_actions(socket, environment)? {
        return Ok(actions);
    }
    let mut actions: Vec<zeno_proto::CatalogAction> = zeno_core::input::Action::catalog()
        .into_iter()
        .map(|action| zeno_proto::CatalogAction {
            id: action.id,
            title: action.title,
            daemon_id: String::new(),
            source_title: "core".to_string(),
            takes_pane: action.takes_pane,
            needs_window: action.needs_window,
            ..zeno_proto::CatalogAction::default()
        })
        .collect();
    let target = Target::local(environment)?;
    let answer = ask(
        &target,
        daemon_proto::session_request::Request::ListPluginActions(
            daemon_proto::ListPluginActions {},
        ),
    )?;
    if answer.outcome() == daemon_proto::Outcome::Done
        && let Some(daemon_proto::answer::Detail::PluginActions(catalog)) = answer.detail
    {
        actions.extend(catalog.actions.into_iter().map(|spec| {
            let listed = zeno_core::input::CatalogAction::plugin(
                &spec.id,
                &spec.title,
                "local",
                spec.pane() != daemon_proto::PluginPaneUse::None,
                spec.interactive,
            );
            zeno_proto::CatalogAction {
                id: listed.id,
                title: listed.title,
                daemon_id: listed.daemon_id,
                source_title: "this machine".to_string(),
                takes_pane: listed.takes_pane,
                needs_window: listed.needs_window,
                ..zeno_proto::CatalogAction::default()
            }
        }));
    }
    Ok(actions)
}

fn window_actions(
    socket: Option<&str>,
    environment: &BTreeMap<String, String>,
) -> Result<Option<(String, Vec<zeno_proto::CatalogAction>)>, Trouble> {
    use zeno_proto::response::Payload;
    let request = zeno_proto::Request {
        payload: Some(zeno_proto::request::Payload::ListActions(zeno_proto::ListActions {})),
        from_pane: environment.get("ZENO_PANE").cloned().unwrap_or_default(),
        ..zeno_proto::Request::default()
    };
    match dial::ask_routed(&request, socket, environment, WINDOW_PATIENCE) {
        Ok((path, zeno_proto::Response { payload: Some(Payload::Actions(list)) })) => {
            Ok(Some((path, list.actions)))
        }
        Ok((_, zeno_proto::Response { payload: Some(Payload::Failure(f)) })) => {
            Err(Trouble::Refused(f.reason))
        }
        Err(trouble @ Trouble::Refused(_)) => Err(trouble),
        Ok(_) | Err(_) if socket.is_none() => Ok(None),
        Ok(_) => Err(Trouble::Unanswered("the window sent the wrong action list".to_string())),
        Err(trouble) => Err(trouble),
    }
}

fn action_daemon(
    action: &str,
    daemon: Option<&str>,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Target, Trouble> {
    if daemon.is_some() || no_window {
        return resolve_daemon(daemon, socket, no_window, environment);
    }
    let Some((app, catalog)) = window_actions(socket, environment)? else {
        return Target::local(environment);
    };
    let matching: Vec<_> =
        catalog.iter().filter(|spec| spec.id == action && !spec.daemon_id.is_empty()).collect();
    if matching.is_empty() {
        return resolve_daemon(None, socket, no_window, environment);
    }
    let reply = dial::ask_within(&crate::read_window(), Some(&app), environment, WINDOW_PATIENCE)?;
    let Some(zeno_proto::response::Payload::Window(window)) = reply.payload else {
        return Err(Trouble::Unanswered("the window sent no daemon list".into()));
    };
    let owners: BTreeSet<_> = matching.iter().map(|spec| spec.daemon_id.as_str()).collect();
    let owner = if owners.len() == 1 {
        owners.first().copied()
    } else if matching.iter().all(|spec| spec.run_on.as_deref() == Some("workstation")) {
        let mut local = window.daemons.iter().filter(|machine| {
            machine.host.is_empty() && owners.contains(machine.daemon_id.as_str())
        });
        local.next().filter(|_| local.next().is_none()).map(|machine| machine.daemon_id.as_str())
    } else {
        None
    };
    let Some(owner) = owner else {
        let owners = owners.into_iter().collect::<Vec<_>>().join(", ");
        return Err(Trouble::Refused(format!(
            "action {action} is ambiguous. It is registered on {owners}. Use `--daemon <name>` to choose one."
        )));
    };
    target_named(owner, &window, &app, environment)
}

/// The daemon `--daemon` names, by the id `zeno window` gives it, or this machine's. A window named
/// with `--socket` is the one whose daemon is meant, and is refused rather than passed over.
pub(crate) fn resolve_daemon(
    daemon: Option<&str>,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Target, Trouble> {
    if let Some(socket) = socket {
        let answer =
            dial::ask_within(&crate::read_window(), Some(socket), environment, WINDOW_PATIENCE)?;
        let Some(zeno_proto::response::Payload::Window(window)) = answer.payload else {
            return Err(Trouble::Refused(format!("the Zeno at {socket} did not list its daemons")));
        };
        // The one the app itself takes for a request that names none.
        let first_local = window
            .daemons
            .iter()
            .find(|machine| machine.host.is_empty() && !machine.socket.is_empty())
            .map_or("local", |machine| machine.daemon_id.as_str());
        return target_named(daemon.unwrap_or(first_local), &window, socket, environment);
    }
    if let Some(named) = daemon {
        if !no_window {
            match dial::ask_routed(&crate::read_window(), socket, environment, WINDOW_PATIENCE) {
                Ok((
                    socket,
                    zeno_proto::Response {
                        payload: Some(zeno_proto::response::Payload::Window(window)),
                    },
                )) => return target_named(named, &window, &socket, environment),
                Err(trouble @ Trouble::Refused(_)) => return Err(trouble),
                _ => {}
            }
        }
        if named != "local" {
            return Err(Trouble::Refused(format!(
                "--daemon {named} needs an open Zeno window to reach another daemon"
            )));
        }
    }
    Target::local(environment)
}

fn target_named(
    name: &str,
    window: &zeno_proto::Window,
    socket: &str,
    environment: &BTreeMap<String, String>,
) -> Result<Target, Trouble> {
    let found = window
        .daemons
        .iter()
        .find(|machine| machine.daemon_id == name && !machine.socket.is_empty())
        .ok_or_else(|| {
            Trouble::Refused(format!("this window is attached to no daemon called {name}"))
        })?;
    Target::on(found, dial::far_pane(window, environment), socket, environment)
}

fn daemon_run_action(
    target: &Target,
    action: &str,
    pane: Option<String>,
    caller_pane: Option<String>,
    args_json: String,
) -> Result<daemon_proto::PluginActionOutcome, Trouble> {
    let answer = ask(
        target,
        daemon_proto::session_request::Request::RunPluginAction(daemon_proto::RunPluginAction {
            action: action.to_string(),
            args_json,
            pane,
            caller: daemon_proto::PluginCaller::Cli.into(),
            caller_pane,
            ..Default::default()
        }),
    )?;
    if answer.outcome() != daemon_proto::Outcome::Done {
        if let Some(reason) = answer.reason.strip_prefix(daemon_proto::PLUGIN_ACTION_UNKNOWN) {
            return Err(Trouble::Unanswered(reason.to_string()));
        }
        return Err(Trouble::Refused(answer.reason));
    }
    match answer.detail {
        Some(daemon_proto::answer::Detail::PluginActionOutcome(outcome)) => Ok(outcome),
        _ => Err(Trouble::Unanswered("the daemon sent no action result".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::{Arc, Mutex};

    use daemon_proto::connection::{receive, send};

    /// A daemon listening in `directory` that gives its one connection to `serve`.
    fn fake_daemon(
        directory: &Path,
        name: &str,
        serve: impl FnOnce(UnixStream) + Send + 'static,
    ) -> zeno_proto::Machine {
        let socket = directory.join(name);
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || serve(listener.accept().unwrap().0));
        zeno_proto::Machine {
            daemon_id: name.to_string(),
            socket: socket.display().to_string(),
            ..Default::default()
        }
    }

    fn welcome(stream: &mut UnixStream) {
        let _hello: Option<daemon_proto::Hello> = receive(stream).unwrap();
        let welcome = daemon_proto::hello_answer::Answer::Welcome(daemon_proto::Welcome::default());
        send(stream, &daemon_proto::HelloAnswer { answer: Some(welcome) }).unwrap();
    }

    #[test]
    fn window_warns_about_scoped_compaction_only_on_pre_1_14_daemons() {
        let directory = PathBuf::from(format!("/tmp/zeno-compact-window-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.toml");
        let environment = BTreeMap::from([("ZENO_CONFIG".into(), path.display().to_string())]);
        let config_cases = [
            ("", false),
            ("[plugins.compaction]\ncompact_at = 85", false),
            ("[plugins.compaction]\nnudge_at = 60", true),
            ("[harness.claude]\nplugins.compaction.compact_at = 75", true),
            ("[[directory]]\npath = '/work'\nplugins.compaction.nudge_at_tokens = 8000", true),
        ];
        for (index, (config, expected)) in config_cases.into_iter().enumerate() {
            std::fs::write(&path, config).unwrap();
            let daemon = |minor| {
                fake_daemon(&directory, &format!("d-{minor}-{index}"), move |mut stream| {
                    let _: daemon_proto::Hello = receive(&mut stream).unwrap().unwrap();
                    let protocol = Some(daemon_proto::Version { major: 1, minor });
                    let welcome = daemon_proto::Welcome { protocol, ..Default::default() };
                    let answer = daemon_proto::hello_answer::Answer::Welcome(welcome);
                    send(&mut stream, &daemon_proto::HelloAnswer { answer: Some(answer) }).unwrap();
                    let _ = receive::<daemon_proto::Request>(&mut stream);
                })
            };
            let window =
                zeno_proto::Window { daemons: vec![daemon(13), daemon(14)], ..Default::default() };
            let response = zeno_proto::Response {
                payload: Some(zeno_proto::response::Payload::Window(window)),
            };
            let text = crate::answer_here(&response, false, &environment).unwrap();
            let mut blocks = text.split("\n\n");
            let old = blocks.next().unwrap();
            let new = blocks.next().unwrap();
            assert!(old.contains("d-13-"), "{text}");
            assert!(new.contains("d-14-"), "{text}");
            assert_eq!(old.contains("Update Zeno"), expected, "{config:?}: {text}");
            assert!(!new.contains("Update Zeno"), "{text}");

            let json = crate::answer_here(&response, true, &environment).unwrap();
            assert_eq!(json, crate::answer_here(&response, true, &BTreeMap::new()).unwrap());
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// `zeno window` says what a daemon that answers reports while others that accepted have
    /// stalled, before their handshake or after. The stalled ones let go only once the answer has
    /// been read, so a `zeno window` that waited for them in turn would run out of patience.
    #[test]
    fn a_stalled_daemon_does_not_hold_up_what_another_reports() {
        // Short, since a socket's path may be only about 100 bytes.
        let directory = PathBuf::from(format!("/tmp/zeno-stalled-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let patience = Duration::from_secs(30);
        let (answer_read, let_go) = mpsc::channel::<()>();
        let let_go = Arc::new(Mutex::new(let_go));
        let stall = move |stream: UnixStream| {
            // Ends when the sender is dropped, for every stalled daemon.
            let _ = let_go.lock().unwrap().recv_timeout(patience * 2);
            drop(stream);
        };
        let silent = fake_daemon(&directory, "silent", stall.clone());
        let welcoming = fake_daemon(&directory, "welcoming", move |mut stream| {
            welcome(&mut stream);
            stall(stream);
        });
        let answering = fake_daemon(&directory, "answering", |mut stream| {
            welcome(&mut stream);
            let request: daemon_proto::Request = receive(&mut stream).unwrap().unwrap();
            let broken = daemon_proto::PluginReport {
                name: "broken".into(),
                health: daemon_proto::PluginHealth::Failed.into(),
                ..Default::default()
            };
            let plugins = daemon_proto::Plugins { plugins: vec![broken], ..Default::default() };
            let answer = daemon_proto::Answer {
                id: request.id,
                detail: Some(daemon_proto::answer::Detail::Plugins(plugins)),
                ..Default::default()
            };
            let message = Some(daemon_proto::control_message::Message::Answer(answer));
            send(&mut stream, &daemon_proto::ControlMessage { message }).unwrap();
            let _ = receive::<daemon_proto::Request>(&mut stream);
            drop(answer_read);
        });

        let began = Instant::now();
        let window = zeno_proto::Window {
            daemons: vec![silent, welcoming, answering.clone()],
            ..zeno_proto::Window::default()
        };
        let mut local = crate::render::Local::default();
        inspect_window_within(&window, None, &BTreeMap::new(), &mut local, patience);
        let found = local.troubled_plugins;
        let took = began.elapsed();
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(found.keys().collect::<Vec<_>>(), [&answering.socket]);
        assert_eq!(found[&answering.socket][0].name, "broken");
        assert!(took < patience, "it took {took:?}");
    }

    #[test]
    fn a_daemon_that_never_answers_is_given_up_on() {
        let directory = PathBuf::from(format!("/tmp/zeno-silent-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let (_held, let_go) = mpsc::channel::<()>();
        let silent = fake_daemon(&directory, "silent", move |stream| {
            let _ = let_go.recv();
            drop(stream);
        });
        let window = zeno_proto::Window { daemons: vec![silent], ..Default::default() };
        let mut local = crate::render::Local::default();
        let patience = Duration::from_millis(50);
        let began = Instant::now();
        inspect_window_within(&window, None, &BTreeMap::new(), &mut local, patience);
        let took = began.elapsed();
        let _ = std::fs::remove_dir_all(&directory);
        assert!(local.troubled_plugins.is_empty());
        // Well over the patience, for a busy machine, and under the 5 s a handshake is given.
        assert!(took < Duration::from_secs(3), "it took {took:?}");
    }

    /// A package plugin says which package and commit it came from, where the daemon knows.
    #[test]
    fn a_package_plugin_names_its_package() {
        let mut report = daemon_proto::PluginReport {
            name: "greeter".into(),
            version: "1.0.0".into(),
            source: daemon_proto::PluginSourceKind::Package.into(),
            health: daemon_proto::PluginHealth::Running.into(),
            package: "widgets@0123456789ab".into(),
            ..Default::default()
        };
        let line = anstream::adapter::strip_str(&listed(&report, 7)).to_string();
        assert_eq!(line, "greeter  running · 1.0.0 · from the package widgets@0123456789ab");
        assert_eq!(report_json(&report, "here", "/s")["package"], "widgets@0123456789ab");
        report.package.clear();
        let line = anstream::adapter::strip_str(&listed(&report, 7)).to_string();
        assert_eq!(line, "greeter  running · 1.0.0 · from a package");
    }

    /// `status` with no plugin named says who pushed what runs, so a person with two machines
    /// pushing to one daemon can tell whose config it is running.
    #[test]
    fn status_names_who_pushed_the_plugins() {
        let answered = |pushed_by: &str| Answered {
            target: Target { machine: "devenv".into(), socket: "/s".into(), relay: None },
            reports: Ok(Vec::new()),
            pushed_by: pushed_by.into(),
        };
        let pushed = [answered("Zeno 0.31.0 on studio")];
        let all = PluginTask::Status { name: None, sort: None };
        let text = anstream::adapter::strip_str(&said(&all, &pushed)).to_string();
        assert_eq!(text, "Pushed by Zeno 0.31.0 on studio.\nNo plugins.");
        let named =
            said(&PluginTask::Status { name: Some("compaction".into()), sort: None }, &pushed);
        assert!(!named.contains("Pushed by"), "{named}");
        let json = said_json(&all, &pushed);
        assert_eq!(json["pushes"][0]["pushed_by"], "Zeno 0.31.0 on studio");
        assert_eq!(json["pushes"][0]["machine"], "devenv");
        let nothing = said_json(&all, &[answered("")]);
        assert_eq!(nothing["pushes"], json!([]));
    }

    #[test]
    fn status_renders_diagnostics_in_text_and_json() {
        let answered = [Answered {
            target: Target { machine: "devenv".into(), socket: "/s".into(), relay: None },
            reports: Ok(vec![daemon_proto::PluginReport {
                name: "subject".into(),
                health: daemon_proto::PluginHealth::Running.into(),
                invocations_total: 8,
                errors_total: 1,
                breaker_trips_total: 2,
                slow_handlers_total: 3,
                cpu_us_total: 120_000,
                cpu_us_max: 30_000,
                memory_peak_bytes: 4000,
                exec_active: 1,
                exec_total: 4,
                exec_failed: 2,
                exec_timed_out: 1,
                exec_slowest_ms: 200,
                intents_called: 6,
                intents_refused: 3,
                pending_intents: vec![daemon_proto::PendingPluginIntent {
                    operation: "budget".into(),
                    intent: "post".into(),
                    submission: 17,
                    pane: Some("p1".into()),
                    reason: "waiting_for_conversation_home".into(),
                    daemon: None,
                }],
                recent_errors: vec![daemon_proto::PluginRecentError {
                    at_ms: 42,
                    handler: "timer".into(),
                    message: "failed to advance".into(),
                    traceback: "init.lua:1".into(),
                }],
                ..Default::default()
            }]),
            pushed_by: String::new(),
        }];
        let task = PluginTask::Status { name: Some("subject".into()), sort: None };
        let text = said(&task, &answered);
        for expected in [
            "handler steps 8 · errors 1 · breaker trips 2 · slow 3",
            "CPU 120000 µs total, 30000 µs max",
            "exec 1 active, 4 admitted, 2 failed, 1 timed out · slowest 200 ms",
            "intents 6 called, 3 refused",
            "pending post #17 (budget) about p1 · waiting for the conversation's home daemon",
            " · timer · failed to advance",
            "init.lua:1",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        let json = said_json(&task, &answered);
        let report = &json["plugins"][0];
        let expected = json!({
            "invocations_total": 8, "errors_total": 1, "breaker_trips_total": 2,
            "slow_handlers_total": 3, "cpu_us_total": 120_000, "cpu_us_max": 30_000,
            "memory_peak_bytes": 4000, "exec_active": 1, "exec_total": 4, "exec_failed": 2,
            "exec_timed_out": 1, "exec_slowest_ms": 200, "intents_called": 6, "intents_refused": 3,
            "pending_intents": [{
                "operation": "budget", "intent": "post", "submission": 17, "pane": "p1",
                "reason": "waiting_for_conversation_home", "daemon": null,
            }],
            "recent_errors": [{
                "at_ms": 42, "handler": "timer", "message": "failed to advance", "traceback": "init.lua:1",
            }],
        });
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&report[key], value, "{key}");
        }
        assert!(
            said_json(&PluginTask::List, &answered)["plugins"][0].get("recent_errors").is_none()
        );
    }

    /// An error reads as the plugin raised it, with nothing in it that could drive a terminal.
    #[test]
    fn status_prints_an_error_as_it_was_raised() {
        let mut lines = Vec::new();
        let error = daemon_proto::PluginRecentError {
            at_ms: 1_798_351_964_262,
            handler: "action \"boom\"".into(),
            message: "init.lua:3: attempt to index a nil value (local 'x')\u{1b}[2J".into(),
            traceback: "stack traceback:\n\t[C]: in function 'error'".into(),
        };
        let report =
            daemon_proto::PluginReport { recent_errors: vec![error], ..Default::default() };
        diagnostic_lines(&report, &mut lines);
        let text = lines.join("\n");
        for expected in [
            " · action \"boom\" · init.lua:3: attempt to index a nil value (local 'x')\\u{1b}[2J",
            "\n    stack traceback:\n    [C]: in function 'error'",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("since epoch"), "{text}");
    }

    #[test]
    fn a_local_time_has_its_date_when_that_is_not_today() {
        // 2026-12-27T00:12:44Z, and an hour later.
        let (at, now) = (1_798_330_364_262, 1_798_333_964_262);
        assert_eq!(local_time(at, now, |_| 0), "00:12:44");
        assert_eq!(local_time(at, now + 86_400_000, |_| 0), "2026-12-27 00:12:44");
        // Half an hour west of UTC, the two are on either side of midnight.
        assert_eq!(local_time(at, now, |_| -1800), "2026-12-26 23:42:44");
    }

    #[test]
    fn status_sorts_each_daemon_for_both_renderers() {
        let report = |name: &str, cpu_us_total, errors_total, memory_peak_bytes| {
            daemon_proto::PluginReport {
                name: name.into(),
                cpu_us_total,
                errors_total,
                memory_peak_bytes,
                ..Default::default()
            }
        };
        for (sort, expected) in [
            (None, ["charlie", "alpha", "bravo"]),
            (Some(PluginSort::Cpu), ["charlie", "bravo", "alpha"]),
            (Some(PluginSort::Errors), ["alpha", "charlie", "bravo"]),
            (Some(PluginSort::Memory), ["bravo", "charlie", "alpha"]),
        ] {
            let task = PluginTask::Status { name: None, sort };
            let answer = daemon_proto::Answer {
                outcome: daemon_proto::Outcome::Done.into(),
                detail: Some(daemon_proto::answer::Detail::Plugins(daemon_proto::Plugins {
                    running: true,
                    plugins: vec![
                        report("charlie", 9, 1, 5),
                        report("alpha", 1, 9, 5),
                        report("bravo", 5, 1, 9),
                    ],
                    ..Default::default()
                })),
                ..Default::default()
            };
            let answered = [Answered {
                target: Target { machine: "devenv".into(), socket: "/s".into(), relay: None },
                reports: reports_in(&task, answer),
                pushed_by: String::new(),
            }];
            let rendered = said(&task, &answered);
            let text = anstream::adapter::strip_str(&rendered).to_string();
            let names = text
                .lines()
                .filter(|line| !line.starts_with(' '))
                .map(|line| line.split_ascii_whitespace().next().unwrap());
            assert_eq!(names.collect::<Vec<_>>(), expected);
            let json = said_json(&task, &answered);
            let names =
                json["plugins"].as_array().unwrap().iter().map(|row| row["name"].as_str().unwrap());
            assert_eq!(names.collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn status_says_how_many_operations_are_remembered_and_how_many_were_dropped() {
        let running = daemon_proto::PluginReport {
            name: "compaction".to_string(),
            health: daemon_proto::PluginHealth::Running.into(),
            ..daemon_proto::PluginReport::default()
        };
        let line = |report: &daemon_proto::PluginReport| {
            detailed(report).into_iter().find(|line| line.contains("remembered"))
        };
        assert_eq!(line(&running), None);
        let some = daemon_proto::PluginReport { operations: 3, ..running.clone() };
        assert_eq!(line(&some).as_deref(), Some("  3 operations remembered"));
        let full =
            daemon_proto::PluginReport { operations: 2048, operations_forgotten: 5, ..running };
        assert_eq!(
            line(&full).as_deref(),
            Some(
                "  2048 operations remembered, 5 forgotten to make room: a call under one of those \
                 names acts again"
            )
        );
    }

    fn welcome_current(stream: &mut UnixStream) {
        let _hello: Option<daemon_proto::Hello> = receive(stream).unwrap();
        let welcome = daemon_proto::hello_answer::Answer::Welcome(daemon_proto::Welcome {
            protocol: Some(daemon_proto::version::PROTOCOL),
            ..Default::default()
        });
        send(stream, &daemon_proto::HelloAnswer { answer: Some(welcome) }).unwrap();
    }

    /// `zeno action run` passes `$ZENO_PANE` as `caller_pane` separately from `--pane`.
    #[test]
    fn run_action_passes_zeno_pane_as_caller_pane() {
        let directory = PathBuf::from(format!("/tmp/zeno-action-caller-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let (tx, rx) = mpsc::channel();
        let daemon = fake_daemon(&directory, "d", move |mut stream| {
            welcome_current(&mut stream);
            let request: daemon_proto::Request = receive(&mut stream).unwrap().unwrap();
            let Some(daemon_proto::request::Service::Session(session)) = request.service else {
                panic!("unexpected request: {:?}", request.service);
            };
            let Some(daemon_proto::session_request::Request::RunPluginAction(asked)) =
                session.request
            else {
                panic!("unexpected session request: {:?}", session.request);
            };
            tx.send((asked.pane, asked.caller_pane)).unwrap();
            let outcome = daemon_proto::PluginActionOutcome {
                stdout: "ok".into(),
                stderr: String::new(),
                exit: 0,
                json: None,
            };
            let answer = daemon_proto::Answer {
                id: request.id,
                outcome: daemon_proto::Outcome::Done.into(),
                detail: Some(daemon_proto::answer::Detail::PluginActionOutcome(outcome)),
                ..Default::default()
            };
            let message = Some(daemon_proto::control_message::Message::Answer(answer));
            send(&mut stream, &daemon_proto::ControlMessage { message }).unwrap();
        });

        let mut env = BTreeMap::new();
        env.insert(daemon::SOCKET.to_string(), daemon.socket);
        env.insert("ZENO_PANE".to_string(), "p1".to_string());
        let mut out = Vec::new();
        let mut errors = Vec::new();
        let code = run_action_task(
            "fixture.whoami",
            Some("p2"),
            None,
            &[],
            None,
            true,
            None,
            &env,
            false,
            &mut out,
            &mut errors,
        );
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&errors));
        assert_eq!(rx.recv().unwrap(), (Some("p2".to_string()), Some("p1".to_string())));
    }

    fn fake_window(directory: &Path, name: &str, payload: zeno_proto::response::Payload) -> String {
        use prost::Message;
        use zeno_proto::frame::{read_frame, write_frame};

        let socket = directory.join(name);
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for i in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let _ = read_frame(&mut stream, 1024 * 1024);
                let reply = if i == 0 {
                    zeno_proto::Response {
                        payload: Some(zeno_proto::response::Payload::Window(
                            zeno_proto::Window::default(),
                        )),
                    }
                } else {
                    zeno_proto::Response { payload: Some(payload.clone()) }
                };
                let _ = write_frame(&mut stream, &reply.encode_to_vec());
            }
        });
        socket.display().to_string()
    }

    /// `zeno action run core.<action>` prints the pane from Made, Asking, and Went payloads.
    #[test]
    fn run_core_action_prints_made_asking_and_went_panes() {
        let directory = PathBuf::from(format!("/tmp/zeno-core-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let env = BTreeMap::new();

        let cases: &[(&str, zeno_proto::response::Payload, &str)] = &[
            (
                "made-callsign",
                zeno_proto::response::Payload::Made(zeno_proto::Made {
                    pane_id: "p2".into(),
                    callsign: "otter".into(),
                    note: String::new(),
                }),
                "otter",
            ),
            (
                "made-id",
                zeno_proto::response::Payload::Made(zeno_proto::Made {
                    pane_id: "p2".into(),
                    callsign: String::new(),
                    note: String::new(),
                }),
                "p2",
            ),
            (
                "asking",
                zeno_proto::response::Payload::Asking(zeno_proto::Asking {
                    daemon_id: "local".into(),
                    pane_id: "p3".into(),
                    group: String::new(),
                }),
                "p3",
            ),
            (
                "went",
                zeno_proto::response::Payload::Went(zeno_proto::Went {
                    daemon_id: "local".into(),
                    pane_id: "p4".into(),
                }),
                "p4",
            ),
        ];

        for (label, payload, expected) in cases {
            let sock_plain = fake_window(&directory, &format!("{label}-plain"), payload.clone());
            let mut out = Vec::new();
            let mut errors = Vec::new();
            let code = run_action_task(
                "core.split_right",
                None,
                None,
                &[],
                Some(&sock_plain),
                false,
                None,
                &env,
                false,
                &mut out,
                &mut errors,
            );
            assert_eq!(code, 0, "{label}: {}", String::from_utf8_lossy(&errors));
            assert_eq!(String::from_utf8(out).unwrap(), format!("{expected}\n"), "{label} plain");

            let sock_json = fake_window(&directory, &format!("{label}-json"), payload.clone());
            let mut out = Vec::new();
            let mut errors = Vec::new();
            let code = run_action_task(
                "core.split_right",
                None,
                None,
                &[],
                Some(&sock_json),
                false,
                None,
                &env,
                true,
                &mut out,
                &mut errors,
            );
            assert_eq!(code, 0, "{label} json: {}", String::from_utf8_lossy(&errors));
            let parsed: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(parsed["stdout"], *expected, "{label} json");
            assert_eq!(parsed["exit"], 0, "{label} json");
        }
        let _ = std::fs::remove_dir_all(&directory);
    }
}
