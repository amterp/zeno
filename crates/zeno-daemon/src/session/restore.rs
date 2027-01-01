use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proto::event::Event as Payload;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::telemetry::event::{ErrorCode, Subsystem};
use zeno_daemon_proto as proto;

use crate::canvas::{self, Document, Store};
use crate::clock;
use crate::pane::{Pane, PaneBody};
use crate::persist::{self, Tab};
use crate::program_resume;
use crate::pty::{self, Grid, Launch};
use crate::screen::{Screen, Settled};
use crate::scrollback::Saver;
use crate::spawn;
use crate::test_hold;

use super::{Programless, Session, Shared, given_name};

/// A process started for a pane, or why it did not.
pub(super) type Started = std::io::Result<pty::Started>;

/// What a pane's process starts as: its argv and environment.
pub(super) type Launched = (Vec<String>, Vec<(OsString, OsString)>);

/// A saved tab whose names are reserved, and whose panes' shells have yet to start.
#[derive(Debug)]
struct Restoring {
    tab: Tab,
    panes: Vec<RestoringPane>,
    /// Where a pane starts when its saved directory is gone.
    home: PathBuf,
    /// What a pane's terminal is built with, for the ones built with their saved scrollback.
    settled: Arc<Settled>,
}

#[derive(Debug)]
struct RestoringPane {
    saved: persist::Pane,
    terminal: Option<RestoringTerminal>,
}

#[derive(Debug)]
struct RestoringTerminal {
    /// What starts its agent's session again, when it starts with that rather than a shell.
    resume: Option<persist::Resume>,
    gave_way: Option<GaveWay>,
    program_resume: Option<ProgramLaunch>,
    /// The configured shell, running the resume when there is one.
    launch: Launched,
    /// The configured shell running nothing, for a resume whose directory is gone.
    plain: Launched,
    /// The default shell, for when the configured one will not start.
    fallback: Launched,
}

/// What a pane comes back without running, and the pane that has its session, by what a person
/// calls it.
#[derive(Debug)]
struct GaveWay {
    resume: persist::Resume,
    holder: String,
}

#[derive(Debug)]
pub(super) struct ProgramLaunch {
    pub(super) record: program_resume::Record,
    pub(super) policy: program_resume::Policy,
    pub(super) daemon: PathBuf,
    pub(super) shell: String,
    pub(super) login: bool,
    pub(super) scripts: PathBuf,
    pub(super) environment: Vec<(OsString, OsString)>,
}

impl ProgramLaunch {
    pub(super) fn start(
        &self,
        name: &str,
        grid: Grid,
        prechecked_cwd: Option<&Path>,
    ) -> Option<Restarted> {
        let started = self.launch(grid, prechecked_cwd);
        if started.is_none() {
            log::warn("daemon.program_resume.skipped", fields! { "pane" => name });
        }
        started
    }

    fn launch(&self, grid: Grid, prechecked_cwd: Option<&Path>) -> Option<Restarted> {
        let (cwd, channel, pending) = self.policy.prepare(&self.record, prechecked_cwd)?;
        let command =
            spawn::ResumeCommand { daemon: self.daemon.to_str()?, channel: channel.as_raw_fd() };
        let argv =
            spawn::resume(&self.shell, self.login, &self.environment, &self.scripts, command);
        let launch = Launch { argv: &argv, environment: &self.environment, cwd: &cwd, grid };
        let mut started = pty::start_with_resume(&launch, Some(channel.as_fd())).ok()?;
        started.pending_resume = Some(pending);
        Some(Restarted { cwd, program: self.shell.clone(), started: Ok(started), resumed: false })
    }
}

/// A saved pane's shell once it has started, or failed to: where, and which program.
#[derive(Debug)]
pub(super) struct Restarted {
    pub(super) cwd: PathBuf,
    program: String,
    pub(super) started: Started,
    /// Whether what started is the pane's agent session resumed, rather than a shell.
    resumed: bool,
}

#[derive(Debug)]
enum RestoredBody {
    /// A pane that runs no program, and what it shows ([`saved_document`]).
    Programless(std::io::Result<Option<Document>>),
    /// A terminal's process, and its terminal when it had scrollback saved.
    Terminal(Restarted, Option<Box<Screen>>),
}

impl Restoring {
    /// Starts each pane's shell in its saved directory, or at home when that is gone. A shell
    /// and never the command a pane was made with: an agent started afresh in every pane is not
    /// what anybody asked for. A pane whose agent reported its session starts that session
    /// again instead, through the shell it drops back to when the agent exits.
    ///
    /// A shell that will not start there - a configured shell since uninstalled, a directory it
    /// may not enter - is tried again as the default shell, in the same directory and then at
    /// home, so a setting that went bad between runs costs neither the panes nor where they
    /// start, and a directory that did costs only where they start.
    fn start(
        &self,
        directories: &HashMap<PathBuf, Option<bool>>,
        resume_directories: &HashMap<String, PathBuf>,
        canvases: &Store,
        scrollback: &Saver,
    ) -> Vec<RestoredBody> {
        self.panes
            .iter()
            .map(|pane| match &pane.terminal {
                None => RestoredBody::Programless(saved_document(&pane.saved, canvases)),
                Some(terminal) => {
                    let restarted =
                        self.start_terminal(&pane.saved, terminal, directories, resume_directories);
                    let grid = pane.saved.grid.expect("the state file checked this grid");
                    let mut screen = restarted
                        .started
                        .is_ok()
                        .then(|| scrollback.brought_back(&pane.saved.name, grid, &self.settled))
                        .flatten();
                    if let Some(GaveWay { holder, .. }) = &terminal.gave_way {
                        screen = screen.or_else(|| Screen::new(grid, &self.settled).ok());
                        if let Some(screen) = &mut screen {
                            screen.note(&format!(
                                "Zeno: this pane's session came back in pane {holder}, so no \
                                 agent was started here."
                            ));
                        }
                    }
                    let screen = screen.map(Box::new);
                    RestoredBody::Terminal(restarted, screen)
                }
            })
            .collect()
    }

    fn start_terminal(
        &self,
        pane: &persist::Pane,
        terminal: &RestoringTerminal,
        directories: &HashMap<PathBuf, Option<bool>>,
        resume_directories: &HashMap<String, PathBuf>,
    ) -> Restarted {
        let grid = pane.grid.expect("the state file checked this terminal's grid");
        if let Some(launch) = &terminal.program_resume {
            if let Some(cwd) = resume_directories.get(&pane.name) {
                if let Some(first) = launch.start(&pane.name, grid, Some(cwd)) {
                    return first;
                }
            } else {
                log::warn("daemon.program_resume.skipped", fields! { "pane" => pane.name });
            }
        }
        let saved = &pane.cwd;
        let cwd = match directories.get(saved).copied().flatten() {
            Some(true) => saved.clone(),
            Some(false) => {
                log::warn(
                    "daemon.state.cwd_gone",
                    fields! {
                        "pane" => pane.name,
                        "cwd" => saved.display(),
                        "impact" => "the pane's shell starts in the home directory instead",
                        "check" => "whether the directory was removed or its mount is gone",
                    },
                );
                self.home.clone()
            }
            None => {
                log::warn(
                    "daemon.state.cwd_unanswered",
                    fields! {
                        "pane" => pane.name,
                        "cwd" => saved.display(),
                        "seconds" => DIRECTORY_PATIENCE.as_secs(),
                        "impact" => "the pane's shell starts in the home directory \
                                     instead, and a thread still waiting on the directory \
                                     is left until it answers",
                        "check" => "whether the directory is on a network mount that has \
                                    hung",
                    },
                );
                self.home.clone()
            }
        };
        // A session resumed anywhere but where it ran finds no conversation to resume, so a
        // pane whose directory is gone comes back as a shell, and its agent as stopped.
        let resumes = terminal.resume.is_some() && cwd == *saved;
        if terminal.resume.is_some() && !resumes {
            log::warn(
                "daemon.state.resume_skipped",
                fields! {
                    "pane" => pane.name,
                    "impact" => "the pane comes back as a shell rather than running its \
                                 agent's session, which would not find its conversation \
                                 from another directory",
                    "check" => "the daemon.state.cwd line above says why the directory \
                                could not be used; restore it and start the session \
                                again by hand",
                },
            );
        }
        let launch = if resumes { &terminal.launch } else { &terminal.plain };
        let mut first = start_launched(launch, &cwd, grid);
        first.resumed = resumes;
        let Err(error) = first.started else { return first };
        log::warn(
            "daemon.state.fallback",
            fields! {
                "pane" => pane.name,
                "program" => first.program,
                "cwd" => cwd.display(),
                "error" => error,
                "impact" => "the default shell is tried instead, in this directory and \
                             then at home",
                "check" => "whether the configured shell still exists, and whether the \
                            directory can be entered",
            },
        );
        let fallback = start_launched(&terminal.fallback, &cwd, grid);
        if fallback.started.is_ok() || cwd == self.home {
            return fallback;
        }
        start_launched(&terminal.fallback, &self.home, grid)
    }
}

/// The names of the flags among `arguments`, space-separated: `--model --settings`. A flag's
/// value, whether after `=` or as the next word, is left out.
pub(super) fn flag_names(arguments: &[String]) -> String {
    arguments
        .iter()
        .filter(|word| word.starts_with('-'))
        .map(|flag| flag.split('=').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

/// How long restoring waits to learn whether a pane's saved directory is there. A directory on a
/// mount that has hung never answers, and would otherwise hold every tab after it back.
const DIRECTORY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether each of `paths` is a directory, asked by `probe` on a thread per path, all at once
/// and given `within` between them: N panes on a hung mount cost `within`, not N times it. None
/// for a path that did not answer in time; its thread is left waiting, one per such directory.
fn probe_directories(
    paths: impl IntoIterator<Item = PathBuf>,
    within: std::time::Duration,
    probe: fn(&Path) -> bool,
) -> HashMap<PathBuf, Option<bool>> {
    let deadline = clock::machine_now() + within;
    let (answer, answered) = std::sync::mpsc::channel();
    let mut found = HashMap::new();
    let mut waiting = 0;
    for path in paths {
        if found.contains_key(&path) {
            continue;
        }
        found.insert(path.clone(), None);
        let answer = answer.clone();
        let spawned =
            std::thread::Builder::new().name("probe directory".to_string()).spawn(move || {
                let is_dir = probe(&path);
                let _ = answer.send((path, is_dir));
            });
        waiting += usize::from(spawned.is_ok());
    }
    while waiting > 0 {
        let left = deadline.saturating_duration_since(clock::machine_now());
        let Ok((path, is_dir)) = answered.recv_timeout(left) else { break };
        found.insert(path, Some(is_dir));
        waiting -= 1;
    }
    found
}

fn start_launched((argv, environment): &Launched, cwd: &Path, grid: Grid) -> Restarted {
    let launch = Launch { argv, environment, cwd, grid };
    Restarted {
        cwd: cwd.to_path_buf(),
        program: argv[0].clone(),
        started: pty::start(&launch),
        resumed: false,
    }
}

/// A pane as the state file keeps it.
pub(super) fn saved_pane(pane: &Pane, keep_post_history: bool) -> persist::Pane {
    let terminal = pane.body.terminal();
    let mut episodes = pane.episodes.saved(&pane.record, keep_post_history);
    if let Some((terminal, facts)) = terminal.zip(pane.record.facts.as_ref())
        && episodes.wait.is_some()
    {
        episodes.wait_end = crate::episodes::WaitEnd {
            pid: facts.waiting_until_exits,
            process_started: terminal.turns.wait_process_started,
            senders: facts.waiting_until_messages_from.clone(),
            carried: terminal.turns.wait_carried,
        };
    }
    persist::Pane {
        name: pane.record.pane.clone(),
        quick_terminal: pane.record.quick_terminal,
        show_in_sidebar: pane.record.show_in_sidebar,
        label: pane.record.name.clone(),
        color: pane.record.color.clone(),
        label_from_session: pane.record.name_from_session,
        callsign: pane.record.callsign.clone(),
        cwd: PathBuf::from(&pane.record.directory),
        grid: terminal.map(|terminal| terminal.io.grid()),
        canvas: pane.record.canvas().map(|canvas| persist::Canvas {
            opened_by: canvas.opened_by.clone(),
            is_empty: canvas.revision == 0,
        }),
        conversation: pane.record.conversation().cloned(),
        rows: match &pane.body {
            PaneBody::Rows(screen) => Some(persist::Rows { grid: screen.grid() }),
            _ => None,
        },
        typed: pane.view.as_ref().map(|view| view.saved()),
        resume: terminal.and_then(|terminal| terminal.resume.clone()),
        program_resume: terminal.and_then(|terminal| terminal.io.program_resume(false)),
        crash_resume: terminal.and_then(|terminal| terminal.crash_resume.clone()),
        quiet: pane.record.quiet,
        parent: pane.record.parent.clone(),
        parent_closed: pane.record.parent_closed,
        quiet_before_orphaned: pane.quiet_before_orphaned,
        plugin_settings: persist::plugin_settings(&pane.record.plugin_settings),
        kept_after_parent_closed: pane.kept_after_parent_closed,
        hidden_from: pane.hidden_from.clone(),
        window_float: pane.record.window_float.as_ref().map(|float| persist::WindowFloat {
            workstation_daemon: float.workstation_daemon.clone(),
            window_id: float.window_id.clone(),
        }),
        window_float_rev: pane.record.window_float_rev,
        context_generation: pane.record.context_generation,
        episodes,
    }
}

impl Programless {
    /// A saved pane that runs no program, showing `document` when it is a canvas with one.
    pub(crate) fn saved(saved: &persist::Pane, document: Option<&Document>) -> Programless {
        use proto::pane::Kind;
        let kind = if let Some(conversation) = &saved.conversation {
            Some(Kind::Conversation(conversation.clone()))
        } else if saved.rows.is_some() {
            Some(Kind::Rows(proto::Rows {}))
        } else {
            saved.canvas.as_ref().map(|canvas| {
                let opened_by = canvas.opened_by.clone();
                Kind::Canvas(match document {
                    Some(document) => document.metadata(opened_by),
                    None => canvas::nothing_written(opened_by),
                })
            })
        };
        let title = saved.conversation.as_ref().map(|conversation| conversation.group.clone());
        let record = proto::Pane {
            pane: saved.name.clone(),
            name: saved.label.clone(),
            color: saved.color.clone(),
            callsign: saved.callsign.clone(),
            quiet: saved.quiet,
            show_in_sidebar: saved.show_in_sidebar,
            state_since_ms: saved.episodes.state_since_ms,
            reopened_after: saved.episodes.reopened_after(),
            title: title.unwrap_or_default(),
            kind,
            r#type: saved.type_record(),
            type_title: saved.type_title(),
            plugin_settings: persist::plugin_settings_record(&saved.plugin_settings),
            ..proto::Pane::default()
        };
        Programless {
            record,
            typed: saved.typed.clone(),
            grid: saved.rows.as_ref().map(|rows| rows.grid),
            hidden_from: saved.hidden_from.clone(),
        }
    }
}

/// What a saved pane that runs no program shows, when that is kept in a file of its own.
pub(crate) fn saved_document(
    saved: &persist::Pane,
    canvases: &Store,
) -> std::io::Result<Option<Document>> {
    let Some(canvas) = &saved.canvas else { return Ok(None) };
    match canvases.read(&saved.name) {
        Err(error) if canvas.is_empty && error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

/// How long a restore holding a resume waits for the first manifests, which take tens of
/// milliseconds on an idle machine. A machine that has just started is not one, and resuming
/// without them can start a harness's helper in place of its agent. Past this, whatever is keeping
/// them, such as a mount that hangs, keeps the panes no longer.
const RESUME_MANIFESTS_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// What a restore could not bring back, as [`proto::Restored`] names it.
#[derive(Debug, Default)]
struct Lost {
    tabs: Vec<String>,
    /// Every saved pane not brought back, a lost tab's among them.
    panes: Vec<String>,
}

impl Lost {
    fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.panes.is_empty()
    }
}

/// Brings back the tabs a previous run saved, one at a time, each pane's shell starting with
/// the session unlocked. Only then may the persister write: until every saved tab is back, the
/// session holds less than the file, and a write would lose the difference. What could not be
/// brought back is kept in a copy of the file, since the next write leaves it out.
pub(crate) fn restore(shared: &Shared, state: persist::State) {
    test_hold::wait(test_hold::RESTORE);
    let started = clock::machine_now();
    shared.lock().released = state.released_callsigns.into();
    let saved: HashMap<String, persist::Pane> =
        state.panes.into_iter().map(|pane| (pane.name.clone(), pane)).collect();
    let names: Vec<(String, Vec<String>)> = state
        .tabs
        .iter()
        .map(|tab| {
            (tab.name.clone(), tab.layout.local_members().into_iter().map(str::to_string).collect())
        })
        .collect();
    // Every directory asked about up front, together: a hung mount then costs the restore one
    // wait rather than one per pane in it.
    let directories = probe_directories(
        saved.values().filter(|pane| pane.grid.is_some()).map(|pane| pane.cwd.clone()),
        DIRECTORY_PATIENCE,
        Path::is_dir,
    );
    let resume_policy = shared.lock().resume_policy.clone();
    let resume_directories = resume_policy.restore_directories(saved.values().filter_map(|pane| {
        state.settings.resume_agents.unwrap_or(true).then_some(())?;
        if pane.resume.is_some() {
            return None;
        }
        Some((pane.name.as_str(), pane.program_resume.as_ref()?))
    }));
    if saved.values().any(|pane| pane.resume.is_some() || pane.crash_resume.is_some()) {
        // They say whether a saved resume would start a harness's helper instead of its agent.
        shared.detecting.manifests_within(RESUME_MANIFESTS_PATIENCE);
    }
    // One set for the whole restore, so that every pane is judged as the others were.
    let manifests = shared.detecting.manifests();
    let manifests = manifests.as_deref();
    let elsewhere = given_way(&saved, manifests, |cwd| {
        directories.get(cwd).copied().flatten().unwrap_or(false)
    });
    let mut lost = Lost::default();
    let mut done = 0;
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for tab in state.tabs {
            let restoring =
                shared.lock().prepare_restore(tab, &saved, &elsewhere, manifests, &mut lost);
            if let Some(restoring) = restoring {
                let started = restoring.start(
                    &directories,
                    &resume_directories,
                    &shared.canvases,
                    &shared.scrollback,
                );
                shared.lock().restored(restoring, started, &mut lost);
            }
            done += 1;
        }
    }));
    let failed = finished.err().map(|panic| {
        let session = shared.lock();
        for (tab, panes) in &names[done..] {
            if session.tab_index(tab).is_none() && !lost.tabs.contains(tab) {
                lost.tabs.push(tab.clone());
            }
            let gone = |pane: &&String| session.pane_index(pane).is_none();
            for pane in panes.iter().filter(gone) {
                if !lost.panes.contains(pane) {
                    lost.panes.push(pane.clone());
                }
            }
        }
        panic
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string())
    });
    {
        let mut session = shared.lock();
        let open: HashSet<String> =
            session.panes.iter().map(|pane| pane.record.pane.clone()).collect();
        session.closed.retain(|closed| !open.contains(&closed.pane.name));
        session.mend_resumes();
    }
    {
        // Taken apart from the session's lock, which is never held with it. Wakes for panes
        // brought back waited for them, and wait now for their agents.
        let wakes = shared.messages().waiting();
        let session = shared.lock();
        log::info(
            "daemon.state.restored",
            fields! {
                "tabs" => session.tabs.len(),
                "saved_tabs" => names.len(),
                "panes" => session.panes.len(),
                "saved_panes" => saved.len(),
                "wakes" => wakes,
                "ms" => started.elapsed().as_millis(),
            },
        );
    }
    finish_restore(shared, lost, failed.as_deref());
}

/// The pane that comes back in its session, by what a person calls it, for each of `saved` that
/// leaves it there. Where several were saved with one session, those that last ran one of the
/// harness's helpers in it give way to any that ran the agent, or else to the first of them.
/// `resumes_in` says whether a session can be resumed from a directory.
fn given_way(
    saved: &HashMap<String, persist::Pane>,
    manifests: Option<&zeno_detect::Manifests>,
    resumes_in: impl Fn(&Path) -> bool,
) -> HashMap<String, String> {
    let ranked = |pane: &persist::Pane, resume: &persist::Resume| {
        let resumed = pane
            .resume
            .as_ref()
            .filter(|other| resumes_in(&pane.cwd) && resume.same_session(other, manifests))
            .map(|other| other.starts_a_helper(manifests));
        // A crashed agent is not started again here, so a helper's crash claims nothing.
        let crashed = pane.crash_resume.as_ref().filter(|other| {
            resume.same_session(other, manifests) && !other.starts_a_helper(manifests)
        });
        resumed.into_iter().chain(crashed.map(|_| false)).min()
    };
    let mut elsewhere = HashMap::new();
    for (name, pane) in saved {
        let Some(resume) = pane.resume.as_ref().filter(|it| it.starts_a_helper(manifests)) else {
            continue;
        };
        let first = saved
            .values()
            .filter_map(|other| Some((ranked(other, resume)?, &other.name, other)))
            .min_by_key(|&(helper, name, _)| (helper, name));
        if let Some((_, _, holder)) = first.filter(|(_, first, _)| *first != name) {
            let called = holder.callsign.as_ref().unwrap_or(&holder.name);
            elsewhere.insert(name.clone(), called.clone());
        }
    }
    elsewhere
}

/// Ends a restore, however it went: a client waits for [`proto::Restored`] before deciding
/// a saved tab is gone, so it is sent even when restoring failed. `failed` is a panic's message.
fn finish_restore(shared: &Shared, lost: Lost, failed: Option<&str>) {
    if let Some(panic) = failed {
        log::error(
            "daemon.state.restore_failed",
            fields! {
                "panic" => panic,
                "impact" => "the saved tabs are not all back, and nothing is saved for the rest of \
                             this daemon's run; the file keeps what the last run saved",
                "check" => "this is a bug: the panic, here and on the daemon's stderr, says where \
                            restoring stopped",
            },
        );
    }
    let persister = {
        let mut session = shared.lock();
        if session.stopping {
            session.restoring = false;
            return;
        }
        Arc::clone(&session.persister)
    };
    // Outside the lock, as every other disk operation is: a hung disk must not stall every
    // connection.
    let saving = failed.is_none()
        && (lost.is_empty() || keep_what_was_lost(persister.path(), &shared.canvases, &lost));
    let mut session = shared.lock();
    session.restoring = false;
    if session.stopping {
        return;
    }
    let Lost { tabs, panes } = lost;
    session.emit(Payload::Restored(proto::Restored {
        lost_tabs: tabs,
        lost_panes: panes,
        saving_stopped: !saving,
    }));
    session.api.source_changed(zeno_api::SourceState::Current);
    // Only now is a pane that is not here one that did not come back.
    session.settle_window_floats_and_save();
    if saving {
        persister.arm();
    } else {
        persister.off();
    }
}

/// Copies the state file aside before the persister's first write leaves out the saved tabs
/// and panes that did not come back. False when the copy failed, and nothing may be written
/// this run: the file is then the only record of them.
fn keep_what_was_lost(path: &Path, canvases: &Store, lost: &Lost) -> bool {
    match persist::keep_aside(path) {
        Ok(kept) => {
            canvases.keep_recovery(&kept);
            log::warn(
                "daemon.state.unrestored",
                fields! {
                    "lost_tabs" => lost.tabs.join(" "),
                    "lost_panes" => lost.panes.join(" "),
                    "kept" => kept.display(),
                    "impact" => "these saved tabs and panes did not come back, and the next write \
                                 leaves them out of the state file; the file as it was is kept \
                                 aside",
                    "check" => "the daemon.state.* and daemon.pane.not_started records before \
                                this one say why each did not come back",
                },
            );
            true
        }
        Err(error) => {
            log::error(
                "daemon.state.unrestored",
                fields! {
                    "lost_tabs" => lost.tabs.join(" "),
                    "lost_panes" => lost.panes.join(" "),
                    "error" => error,
                    "impact" => "these saved tabs and panes did not come back, and the file \
                                 holding them could not be copied aside, so nothing is saved for \
                                 the rest of this daemon's run",
                    "check" => "the permissions on the state file's directory, and free space",
                },
            );
            false
        }
    }
}

impl Session {
    // -----------------------------------------------------------------------------------------
    // Persistence

    /// What a restart needs of the session now, unless the daemon has begun to stop: then the
    /// session is being closed, and what it held was handed to the persister first
    /// ([`Session::close_everything`]).
    pub(crate) fn saved_unless_stopping(&self) -> Option<persist::State> {
        (!self.stopping).then(|| self.saved())
    }

    /// What the state file holds of the session now: [`Session::persisted`], and for a pane whose
    /// agent has just left, the resume it had ([`RESUME_KEPT_AFTER_AGENT_LEFT`]).
    pub(super) fn saved(&self) -> persist::State {
        let mut state = self.persisted();
        for (saved, pane) in state.panes.iter_mut().zip(&self.panes) {
            let left = pane.body.terminal().and_then(|terminal| terminal.resume_left.as_ref());
            if let Some(left) =
                left.filter(|_| saved.resume.is_none() && saved.program_resume.is_none())
            {
                saved.resume = Some(left.resume.clone());
            }
            if saved.resume.is_none() {
                saved.resume = pane.body.terminal().and_then(|terminal| terminal.gave_way.clone());
            }
            if saved.resume.is_some() {
                saved.program_resume = None;
            }
        }
        state
    }

    /// What a restart needs of the session now.
    pub(crate) fn persisted(&self) -> persist::State {
        self.pane_state(false)
    }

    pub(super) fn pane_state(&self, handoff: bool) -> persist::State {
        let mut state = persist::State {
            work_history_unreadable: false,
            reopening_work_logs: self.persister.reopening_work_logs(),
            version: 1,
            daemon: env!("CARGO_PKG_VERSION").to_string(),
            settings: self.settings.clone(),
            tabs: self.tabs.clone(),
            panes: self.panes.iter().map(|pane| saved_pane(pane, handoff)).collect(),
            released_callsigns: self.released.iter().cloned().collect(),
            pane_operations: self.pane_operations.saved(),
            closed_panes: self.remembered(clock::now_ms()).cloned().collect(),
        };
        if handoff {
            for (saved, pane) in state.panes.iter_mut().zip(&self.panes) {
                pane.episodes.prepare_handoff(&mut saved.episodes);
            }
            for closed in &mut state.closed_panes {
                closed.pane.episodes.carry_posts();
            }
        }
        state.version = state.version_for_contents();
        state
    }

    pub(super) fn retained_canvas_names(&self) -> Vec<String> {
        self.panes
            .iter()
            .filter(|pane| pane.body.canvas().is_some())
            .map(|pane| pane.record.pane.clone())
            .chain(
                self.remembered(clock::now_ms())
                    .filter(|closed| closed.pane.canvas.is_some())
                    .map(|closed| closed.pane.name.clone()),
            )
            .chain(self.reserved.iter().cloned())
            .collect()
    }

    /// The panes whose saved scrollback may still be read: the terminals open now, and the closed
    /// ones a reopen can still bring back.
    pub(super) fn retained_scrollback_names(&self) -> HashSet<String> {
        self.panes
            .iter()
            .filter(|pane| pane.body.terminal().is_some())
            .map(|pane| pane.record.pane.clone())
            .chain(
                self.remembered(clock::now_ms())
                    .filter(|closed| closed.pane.grid.is_some())
                    .map(|closed| closed.pane.name.clone()),
            )
            .chain(self.reserved.iter().cloned())
            .collect()
    }

    /// Checks a saved tab against what is here and reserves its names, for its panes' shells to
    /// start with the session unlocked ([`Restoring::start`]) and [`Session::restored`] to
    /// finish. A tab or pane whose name is already here - a client was quicker - is skipped.
    fn prepare_restore(
        &mut self,
        tab: Tab,
        saved: &HashMap<String, persist::Pane>,
        elsewhere: &HashMap<String, String>,
        manifests: Option<&zeno_detect::Manifests>,
        lost: &mut Lost,
    ) -> Option<Restoring> {
        if self.stopping {
            return None;
        }
        let taken = |session: &Session, name: &str| {
            session.reserved.contains(name)
                || session.pane_index(name).is_some()
                || session.tab_index(name).is_some()
        };
        if taken(self, &tab.name) {
            log::warn(
                "daemon.state.tab_taken",
                fields! {
                    "tab" => tab.name,
                    "impact" => "the saved tab is not brought back, since a client made one \
                                 of that name first",
                },
            );
            let panes = tab.layout.local_members();
            lost.panes.extend(
                panes.into_iter().filter(|pane| saved.contains_key(*pane)).map(str::to_string),
            );
            lost.tabs.push(tab.name);
            return None;
        }
        let mut panes = Vec::new();
        for name in tab.layout.local_members() {
            let Some(pane) = saved.get(name) else { continue };
            if taken(self, name) {
                log::warn(
                    "daemon.state.pane_taken",
                    fields! {
                        "pane" => name,
                        "impact" => "the saved pane is not brought back, since a client made \
                                     one of that name first",
                    },
                );
                lost.panes.push(name.to_string());
                continue;
            }
            // The callsign it had, unless a client's pane took it first; a state file from before
            // callsigns has none, and gets one now.
            let mut pane = pane.clone();
            let callsign = pane
                .callsign
                .take()
                .filter(|callsign| self.callsign_holder(callsign, name).is_none())
                .unwrap_or_else(|| {
                    self.draw_callsign(
                        given_name(pane.label.as_deref()),
                        pane.grid.is_some().then_some(pane.cwd.as_path()),
                        &[],
                    )
                });
            self.naming.insert(callsign.clone(), name.to_string());
            pane.callsign = Some(callsign.clone());
            if pane.grid.is_none() {
                panes.push(RestoringPane { saved: pane, terminal: None });
                continue;
            }
            let called = given_name(pane.label.as_deref()).unwrap_or(&callsign).to_string();
            let which = spawn::Which { pane: name, name: &called, callsign: &callsign };
            let shell = self.settings.shell.clone().unwrap_or_default();
            let gave_way = self.giving_way(&pane, elsewhere, manifests);
            let resume = pane
                .resume
                .as_ref()
                .filter(|_| self.resumes_agents() && gave_way.is_none())
                .map(|resume| resume.for_agent(manifests).runnable(name, &pane.cwd));
            let command = resume
                .as_ref()
                .map(|resume| resume.line(&pty::shell(shell.command.as_deref(), &self.inherited)));
            let launch = self.launch_with(&shell, which, command.as_deref(), &HashMap::new());
            let plain = self.launch_with(&shell, which, None, &HashMap::new());
            let program_resume = (pane.resume.is_none() && self.resumes_agents())
                .then(|| self.program_launch(&shell, which, pane.program_resume.as_ref()))
                .flatten();
            let fallback = proto::Shell { command: None, ..shell };
            let fallback = self.launch_with(&fallback, which, None, &HashMap::new());
            panes.push(RestoringPane {
                saved: pane,
                terminal: Some(RestoringTerminal {
                    resume,
                    gave_way,
                    program_resume,
                    launch,
                    plain,
                    fallback,
                }),
            });
        }
        self.reserved.insert(tab.name.clone());
        for pane in &panes {
            self.reserved.insert(pane.saved.name.clone());
        }
        Some(Restoring { tab, panes, home: self.home.clone(), settled: Arc::clone(&self.settled) })
    }

    /// What `saved` leaves to the pane that has its session, when it does.
    fn giving_way(
        &self,
        saved: &persist::Pane,
        elsewhere: &HashMap<String, String>,
        manifests: Option<&zeno_detect::Manifests>,
    ) -> Option<GaveWay> {
        let name = &saved.name;
        let resume = saved.resume.as_ref().filter(|_| self.resumes_agents())?;
        let holder =
            elsewhere.get(name).cloned().or_else(|| self.gives_way(resume, name, manifests))?;
        log::info(
            "session.resume.gave_way",
            fields! {
                "pane" => name,
                "agent" => resume.agent,
                "session" => resume.session,
                "holder" => holder,
                "impact" => "the pane comes back as a shell and keeps the session, having last run \
                             a helper in its agent's place; restarting its agent resumes it once \
                             the holder closes",
            },
        );
        Some(GaveWay { resume: resume.clone(), holder })
    }

    fn restore_programless(
        &mut self,
        saved: &persist::Pane,
        document: std::io::Result<Option<Document>>,
    ) -> bool {
        if self.stopping {
            return false;
        }
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                self.telemetry.failed(Subsystem::Canvas, ErrorCode::Unreadable);
                log::warn(
                    "daemon.canvas.not_restored",
                    fields! { "pane" => saved.name, "error" => error },
                );
                return false;
            }
        };
        if let Err(why) = self.open_programless(Programless::saved(saved, document.as_ref())) {
            log::warn(
                "daemon.pane.not_restored",
                fields! {
                    "pane" => saved.name,
                    "why" => why,
                    "impact" => "the saved pane is not brought back",
                    "check" => "whether the daemon is out of memory",
                },
            );
            return false;
        }
        self.restored_from_file = true;
        true
    }

    fn restore_terminal(
        &mut self,
        pane: RestoringPane,
        restarted: Restarted,
        brought_back: Option<Screen>,
    ) -> bool {
        let Restarted { cwd, program, started, resumed } = restarted;
        let program = &program;
        let RestoringPane { saved, terminal } = pane;
        let type_title = saved.type_title();
        let name = saved.name;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                Self::could_not_start(&name, program, &cwd, &error);
                return false;
            }
        };
        if self.stopping {
            drop(started.master);
            pty::abandon(started.child.id().cast_signed());
            return false;
        }
        let terminal = terminal.expect("a terminal was started");
        let gave_way = terminal.gave_way.map(|gave_way| gave_way.resume);
        let resume = terminal.resume.filter(|_| resumed);
        let mut episodes = saved.episodes;
        // Settled before the pane opens, since opening it is what tells plugins and clients. A
        // session being started again is no crash, as on a machine that shut down mid-crash.
        if resume.is_some() {
            episodes.crash = None;
        }
        let crash_resume = saved.crash_resume.filter(|_| episodes.crash.is_some());
        let shown_resume = resume.as_ref().or(crash_resume.as_ref());
        let record = proto::Pane {
            pane: name.clone(),
            r#type: saved.typed.as_ref().map(|typed| typed.identity.record()),
            type_title,
            quick_terminal: saved.quick_terminal,
            show_in_sidebar: saved.show_in_sidebar,
            window_float: saved.window_float.map(|float| proto::WindowFloat {
                workstation_daemon: float.workstation_daemon,
                window_id: float.window_id,
                rev: saved.window_float_rev,
            }),
            window_float_rev: saved.window_float_rev,
            name: saved.label,
            color: saved.color,
            name_from_session: saved.label_from_session,
            callsign: saved.callsign,
            directory: cwd.display().to_string(),
            command: resume.as_ref().map(|resume| resume.command.join(" ")),
            quiet: saved.quiet,
            parent: saved.parent,
            parent_closed: saved.parent_closed,
            plugin_settings: persist::plugin_settings_record(&saved.plugin_settings),
            // Whatever agent comes back starts a context no plugin has judged.
            context_generation: saved.context_generation + 1,
            session: shown_resume.map(|resume| resume.session.clone()),
            resume: shown_resume.map(persist::Resume::record),
            // A resumed agent was in its state before the restart, which this daemon did not
            // see; a shell it started, it did.
            state_since_ms: resume.is_none().then(clock::now_ms),
            // As for a new pane: what detection's first look says of a shell.
            state_source: proto::StateSource::Process.into(),
            ..proto::Pane::default()
        };
        if self
            .open(
                record,
                saved.grid.expect("the state file checked this terminal's grid"),
                started,
                program,
                Some(episodes),
                brought_back,
            )
            .is_err()
        {
            return false;
        }
        self.give_type(saved.typed);
        let index = self.pane_index(&name).expect("the pane just opened");
        self.panes[index].quiet_before_orphaned = saved.quiet_before_orphaned;
        self.panes[index].kept_after_parent_closed = saved.kept_after_parent_closed;
        self.panes[index].hidden_from.clone_from(&saved.hidden_from);
        let pane = &mut self.panes[index];
        let terminal = pane.body.terminal_mut().expect("just opened a terminal pane");
        terminal.crash_resume = crash_resume;
        terminal.gave_way = gave_way;
        if let Some(resume) = resume {
            Self::resumed(&name, &resume);
            let index = self.pane_index(&name).expect("the pane just opened");
            let terminal =
                self.panes[index].body.terminal_mut().expect("just opened a terminal pane");
            terminal.session_id = Some(resume.session.clone());
            terminal.restart_env.clone_from(&resume.env);
            terminal.resume = Some(resume);
        }
        self.restored_from_file = true;
        true
    }

    /// Finishes restoring a tab once its panes' shells have started, or failed to. The tab
    /// comes back with the panes that did.
    fn restored(&mut self, restoring: Restoring, started: Vec<RestoredBody>, lost: &mut Lost) {
        let Restoring { tab, panes, .. } = restoring;
        self.reserved.remove(&tab.name);
        for pane in &panes {
            self.reserved.remove(&pane.saved.name);
            self.naming.retain(|_, restoring| *restoring != pane.saved.name);
        }
        let mut back = HashSet::new();
        for (pane, started) in panes.into_iter().zip(started) {
            let name = pane.saved.name.clone();
            let restored = match started {
                RestoredBody::Programless(document) => {
                    self.restore_programless(&pane.saved, document)
                }
                RestoredBody::Terminal(restarted, screen) => {
                    self.restore_terminal(pane, restarted, screen.map(|screen| *screen))
                }
            };
            if restored {
                back.insert(name);
            } else {
                lost.panes.push(name);
            }
        }
        if self.stopping {
            return;
        }
        let mut tab = tab;
        let gone: Vec<String> = tab
            .layout
            .local_members()
            .into_iter()
            .filter(|pane| !back.contains(*pane))
            .map(str::to_string)
            .collect();
        for pane in &gone {
            tab.layout.remove(pane);
        }
        if tab.layout.local_members().is_empty() {
            log::warn(
                "daemon.state.tab_lost",
                fields! {
                    "tab" => tab.name,
                    "impact" => "none of the saved tab's panes started, so it is not brought back",
                    "check" => "the daemon.pane.not_started records before this one",
                },
            );
            lost.tabs.push(tab.name);
            return;
        }
        tab.normalize_zoom();
        let record = tab.record();
        self.tabs.push(tab);
        self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
    }

    /// Says which pane came back running its agent's session: the program, the session, and
    /// which flags went along by name. Never a flag's value or the command as typed - a carried
    /// `--settings` or `--append-system-prompt` can hold a secret, and what somebody typed stays
    /// out of the run log. The pane's own record carries the whole command, for its owner.
    fn resumed(pane: &str, resume: &persist::Resume) {
        let (program, arguments) = resume.command.split_first().unzip();
        let arguments = arguments.unwrap_or_default();
        log::info(
            "daemon.state.resumed",
            fields! {
                "pane" => pane,
                "agent" => resume.agent,
                "session" => resume.session,
                "program" => program.map(String::as_str).unwrap_or_default(),
                "arguments" => arguments.len(),
                "flags" => flag_names(arguments),
                "carried" => resume.uncarried.is_none(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{next_event, scratch, session};
    use super::*;

    /// A conversation pane brought back by a restart or a reopen keeps the plugin settings given
    /// to it alone, as a terminal does.
    #[test]
    fn a_restored_conversation_keeps_its_own_plugin_settings() {
        let mut saved: persist::Pane =
            serde_json::from_value(serde_json::json!({ "pane": "c1" })).unwrap();
        saved.conversation = Some(proto::ConversationTarget::default());
        saved.plugin_settings = persist::plugin_settings(&HashMap::from([(
            "tidy".to_string(),
            r#"{"after":"1m"}"#.to_string(),
        )]));
        let record = Programless::saved(&saved, None).record;
        assert_eq!(record.plugin_settings["tidy"], r#"{"after":"1m"}"#);
    }

    /// A client waits for `restored` before deciding a saved tab is gone, so it arrives even
    /// when the file holding what was lost cannot be kept aside, and says nothing is saved.
    #[test]
    fn restored_arrives_when_what_was_lost_cannot_be_kept_aside() {
        let dir = scratch("unkept");
        // No file there to copy.
        let (shared, mut events) = session(&dir.join("daemon.state.json"));
        let lost = Lost { tabs: vec!["t1".to_string()], panes: vec!["p1".to_string()] };
        finish_restore(&shared, lost, None);
        let expected = proto::Restored {
            lost_tabs: vec!["t1".to_string()],
            lost_panes: vec!["p1".to_string()],
            saving_stopped: true,
        };
        assert_eq!(next_event(&mut events), Payload::Restored(expected));
        assert!(!shared.lock().restoring);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restored_arrives_when_restoring_failed_partway() {
        let dir = scratch("failed");
        let (shared, mut events) = session(&dir.join("daemon.state.json"));
        finish_restore(&shared, Lost::default(), Some("a bug"));
        let expected = proto::Restored { saving_stopped: true, ..proto::Restored::default() };
        assert_eq!(next_event(&mut events), Payload::Restored(expected));
        assert!(!shared.lock().restoring);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A directory on a hung mount never answers whether it is there, and restoring must not
    /// wait on it: the pane starts at home instead. Several of them cost one wait, not one each.
    #[test]
    fn directories_that_do_not_answer_are_given_up_on_together() {
        let hung = |_: &Path| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            true
        };
        let asked = std::time::Instant::now();
        let patience = std::time::Duration::from_millis(500);
        let paths = (0..5).map(|n| PathBuf::from(format!("/hung/{n}")));
        let found = probe_directories(paths, patience, hung);
        assert_eq!(found.len(), 5);
        assert!(found.values().all(Option::is_none));
        assert!(asked.elapsed() < patience * 2, "{:?} for five", asked.elapsed());

        let gone = PathBuf::from("/nonexistent/directory");
        let found = probe_directories(
            [PathBuf::from("/"), gone.clone(), PathBuf::from("/")],
            DIRECTORY_PATIENCE,
            Path::is_dir,
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[Path::new("/")], Some(true));
        assert_eq!(found[&gone], Some(false));
    }

    /// The persist thread's copy and the stop's hand-over happen in holds of one lock, so a
    /// copy after the stop's must see that it has begun, never the closed session.
    #[test]
    fn a_stopping_session_hands_over_what_it_held_and_offers_nothing_after() {
        let dir = scratch("stopping");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        assert!(shared.lock().saved_unless_stopping().is_some());
        shared.lock().close_everything();
        assert_eq!(shared.lock().saved_unless_stopping(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
