//! The programs that power panes (`docs/cli/pane-programs.md`): one process for each open pane, on
//! a thread that starts it, writes to it, reads it and starts it again when it ends.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Debug};
use std::io::{Read, Write};
use std::os::fd::AsRawFd as _;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::Limits as PluginLimits;
use zeno_lua::host::PluginIdentity;
use zeno_lua::pane_code::{Answer, Behavior, CallEnd, Told, Update};
use zeno_lua::program_type::ProgramFile;
use zeno_lua::runtime::PluginType;
use zeno_pane_program::{Driver, Limits, Machine, Opening, Program, Wake};
use zeno_rows::{JsonMap, Size};

use crate::clock;
use crate::pane_view::{Code, Sink as _, ViewHandle};
use crate::plugins::PluginClock;
use crate::programs::{Environment, wait_pipes};
use crate::session::Shared;
use crate::spawn;

mod lines;
mod requests;
mod run;

use requests::Requests;
use run::{Exited, Run};

/// How long a program is waited for after its first, second, third and every later quick exit.
const RESTARTS_AFTER: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// An exit this soon after the start counts as a quick one.
const QUICK: Duration = Duration::from_secs(10);
/// After so many quick exits in a row the program is not started again until somebody asks.
const MOST_QUICK_EXITS: usize = 5;
/// How long a daemon that goes waits for all of them to end.
const ALL_END_WITHIN: Duration = Duration::from_secs(4);

/// The programs of the panes that this daemon holds.
#[derive(Debug)]
pub(crate) struct PanePrograms {
    shared: Weak<Shared>,
    /// What the next run of each program may have its pane hold.
    limits: Mutex<PluginLimits>,
    /// The panes whose program runs, or is between two runs.
    running: Mutex<BTreeSet<String>>,
    ended: Condvar,
}

impl PanePrograms {
    pub(crate) fn new(shared: Weak<Shared>) -> Arc<PanePrograms> {
        Arc::new(PanePrograms {
            shared,
            limits: Mutex::default(),
            running: Mutex::default(),
            ended: Condvar::new(),
        })
    }

    pub(crate) fn set_limits(&self, limits: PluginLimits) {
        *poison::lock(&self.limits, "daemon.pane_programs.limits") = limits;
    }

    fn limits(&self) -> Limits {
        let limits = poison::lock(&self.limits, "daemon.pane_programs.limits");
        Limits { fields_bytes: limits.pane_fields_bytes, lists_bytes: limits.pane_lists_bytes }
    }

    /// Waits until every program has ended. Each was told to before.
    pub(crate) fn wait_until_ended(&self) {
        let running = self.running();
        let waited =
            self.ended.wait_timeout_while(running, ALL_END_WITHIN, |running| !running.is_empty());
        let (running, _) = waited.unwrap_or_else(PoisonError::into_inner);
        if !running.is_empty() {
            log::warn(
                "daemon.pane_program.left",
                fields! {
                    "panes" => running.iter().cloned().collect::<Vec<_>>().join(", "),
                    "impact" => "the programs that power these panes may go on with nobody to \
                                 talk to",
                    "check" => "processes with the name in the type's file whose parent is gone",
                },
            );
        }
    }

    /// Waits until the program that the pane had before has ended, so that two never write one file.
    fn begin(self: &Arc<Self>, pane: &str) -> Begun {
        let running = self.running();
        let waited = self.ended.wait_while(running, |running| running.contains(pane));
        waited.unwrap_or_else(PoisonError::into_inner).insert(pane.to_string());
        Begun { programs: Arc::clone(self), pane: pane.to_string() }
    }

    fn running(&self) -> MutexGuard<'_, BTreeSet<String>> {
        poison::lock(&self.running, "daemon.pane_programs")
    }

    fn environment(&self) -> Option<Arc<Environment>> {
        Some(self.shared.upgrade()?.plugins.login().environment())
    }

    /// What has a `zeno` that the program of `pane` runs speak to this daemon about that pane.
    fn names_zeno(&self, pane: &str) -> BTreeMap<String, String> {
        let socket =
            self.shared.upgrade().map(|shared| shared.lock().socket_path().display().to_string());
        let socket = socket.map(|socket| (spawn::DAEMON_SOCKET.to_string(), socket));
        let pane = (spawn::PANE_NAME.to_string(), pane.to_string());
        socket.into_iter().chain([pane]).collect()
    }

    fn machine(&self) -> Machine {
        let machine = self.shared.upgrade().map(|shared| shared.api.machine()).unwrap_or_default();
        Machine {
            daemon: machine.source.map_or_else(String::new, |source| source.daemon),
            name: machine.name,
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }
}

/// Holds a pane's place among the running programs until it is dropped.
struct Begun {
    programs: Arc<PanePrograms>,
    pane: String,
}

impl Drop for Begun {
    fn drop(&mut self) {
        self.programs.running().remove(&self.pane);
        self.programs.ended.notify_all();
    }
}

/// What runs in each pane of a type whose code is a program.
#[derive(Debug, Clone)]
pub(crate) struct ProgramCode {
    programs: Arc<PanePrograms>,
    plugin: PluginIdentity,
    file: Arc<ProgramFile>,
    program: Program,
    /// The plugin's own directory, on the machine whose app pushed the plugin.
    directory: Option<PathBuf>,
}

impl ProgramCode {
    /// None for a type whose code is not a program.
    pub(crate) fn of(found: &PluginType, programs: &Arc<PanePrograms>) -> Option<ProgramCode> {
        let read = found.read.as_ref().ok()?;
        let file = Arc::clone(read.program.as_ref()?);
        Some(ProgramCode {
            programs: Arc::clone(programs),
            plugin: found.plugin.clone(),
            program: Program {
                pane_type: found.name.clone(),
                declaration: Arc::new(read.declaration.clone()),
                keys: file.keys.clone(),
            },
            file,
            directory: found.directory.clone(),
        })
    }

    /// Whether both run the same program for the plugin as it was loaded once.
    pub(crate) fn is_same(&self, other: &ProgramCode) -> bool {
        Arc::ptr_eq(&self.file, &other.file) && self.directory == other.directory
    }

    /// The program's name, for an error.
    fn name(&self) -> &str {
        &self.file.command[0]
    }
}

impl Code for ProgramCode {
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
        let cannot = |error| format!("The pane's program cannot be started: {error}");
        let (wakes, hears) = UnixStream::pair().map_err(cannot)?;
        wakes.set_nonblocking(true).map_err(cannot)?;
        hears.set_nonblocking(true).map_err(cannot)?;
        let mail = Arc::new(Mail { told: Mutex::default(), wakes });
        let keeper = Keeper {
            code: self.clone(),
            pane: pane.to_string(),
            view,
            mail: Arc::clone(&mail),
            hears,
        };
        std::thread::Builder::new()
            .name("pane-program".into())
            .spawn(move || keeper.keep())
            .map_err(cannot)?;
        Ok(mail)
    }
}

/// What the pane has told the thread of its program, and a pipe that wakes it.
struct Mail {
    told: Mutex<VecDeque<Told>>,
    wakes: UnixStream,
}

impl Debug for Mail {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.debug_struct("Mail").field("waiting", &self.told().len()).finish_non_exhaustive()
    }
}

impl Mail {
    fn told(&self) -> MutexGuard<'_, VecDeque<Told>> {
        poison::lock(&self.told, "daemon.pane_program.mail")
    }

    /// Wakes the thread. A pipe with no room holds a wake already.
    fn wake(&self) {
        let _ = (&self.wakes).write(&[1]);
    }
}

impl Behavior for Mail {
    fn tell(&self, told: Told) {
        self.told().push_back(told);
        self.wake();
    }
}

/// Keeps one pane's program running.
struct Keeper {
    code: ProgramCode,
    pane: String,
    view: ViewHandle,
    mail: Arc<Mail>,
    hears: UnixStream,
}

/// The pane as the next run finds it.
struct Between {
    args: JsonMap,
    fields: JsonMap,
    focus: Option<String>,
    size: Option<Size>,
    on_screen: bool,
}

/// What a wait between two runs came to.
enum Waited {
    /// It is time for the next one.
    Out,
    Closed,
}

impl Keeper {
    fn keep(self) {
        let _begun = self.code.programs.begin(&self.pane);
        let Some(mut between) = self.opened() else { return };
        let mut quick_exits = 0;
        while !self.is_closing() {
            let run = match self.start(&between) {
                Ok(run) => run,
                Err(why) => return self.stay_down(&mut between, &why),
            };
            let Some(exited) = run.run() else { return };
            let Exited { how, lasted, fields, focus, size, on_screen, answers } = exited;
            between = Between { fields, focus, size, on_screen, ..between };
            self.view.update(Update { answers, ..Update::default() });
            quick_exits = if lasted < QUICK { quick_exits + 1 } else { 0 };
            log::warn(
                "plugin.pane_program.ended",
                fields! {
                    "plugin" => &self.code.plugin.name,
                    "type" => &self.code.program.pane_type,
                    "pane" => &self.pane,
                    "how" => &how,
                    "after_ms" => u64::try_from(lasted.as_millis()).unwrap_or(u64::MAX),
                    "quick_exits" => quick_exits,
                    "impact" => "the pane keeps its rows and its saved fields. Calls that the \
                                 program had not answered ended as unknown",
                    "check" => "what the program wrote to stderr just before, in this log",
                },
            );
            let Some(after) = starts_after(quick_exits) else {
                let why = format!("{MOST_QUICK_EXITS} times in a row, {how}");
                return self.stay_down(&mut between, &why);
            };
            let why = format!("{how}. It starts again in {} s", after.as_secs());
            self.view.failed(why.clone());
            if let Waited::Closed = self.wait(&mut between, &why, Some(after)) {
                return;
            }
        }
    }

    /// Whether the pane is done with this code, which has yet to hear so.
    fn is_closing(&self) -> bool {
        self.mail.told().iter().any(|told| matches!(told, Told::Closing { .. }))
    }

    /// Waits for the first thing that code is told.
    fn opened(&self) -> Option<Between> {
        loop {
            let told = self.mail.told().pop_front();
            match told {
                Some(Told::Open { args, fields, focus, size, on_screen }) => {
                    return Some(Between { args, fields, focus, size, on_screen });
                }
                Some(Told::Closing { .. }) => return None,
                Some(_) => {}
                None => self.sleep(None),
            }
        }
    }

    /// Sleeps until the pane tells something, or for so long.
    fn sleep(&self, within: Option<Duration>) {
        let mut pipe =
            [libc::pollfd { fd: self.hears.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        let _ = wait_pipes(&mut pipe, within);
        self.hear_wakes();
    }

    /// Takes the wakes that have arrived.
    fn hear_wakes(&self) {
        let mut bytes = [0; 64];
        while (&self.hears).read(&mut bytes).is_ok_and(|read| read > 0) {}
    }

    fn start(&self, between: &Between) -> Result<Run<'_>, String> {
        let machine = self.code.programs.machine();
        let process = run::start(&self.code, &self.pane, &machine)?;
        let mail = Arc::clone(&self.mail);
        let wake = Wake(Arc::new(move || {
            let mut told = mail.told();
            if told.back() != Some(&Told::SourceChanged) {
                told.push_back(Told::SourceChanged);
            }
            drop(told);
            mail.wake();
        }));
        let limits = self.code.programs.limits();
        let opening = Opening {
            pane: self.pane.clone(),
            machine,
            args: between.args.clone(),
            fields: between.fields.clone(),
            focus: between.focus.clone(),
            size: between.size,
            on_screen: between.on_screen,
        };
        let program = self.code.program.clone();
        let clock = Arc::new(PluginClock::new());
        let (driver, dropped) =
            Driver::new(program, limits, wake, clock, zeno_vt::clusters, opening);
        if !dropped.is_empty() {
            log::warn(
                "plugin.pane_fields.dropped",
                fields! {
                    "plugin" => &self.code.plugin.name,
                    "type" => &self.code.program.pane_type,
                    "pane" => &self.pane,
                    "fields" => dropped.join(", "),
                    "impact" => "the pane starts without what it had saved in them",
                    "check" => "whether `fields` in the type's file changed",
                },
            );
        }
        let requests = Requests::new(
            self.code.programs.shared.clone(),
            self.pane.clone(),
            self.code.plugin.clone(),
            self.view.clone(),
            Arc::clone(&self.mail),
            between.on_screen,
        );
        Ok(Run::new(self, process, driver, requests, between.size, between.on_screen))
    }

    /// Says why the program does not run, and refuses calls until the pane is done with this code,
    /// as it is when a person starts the type again.
    fn stay_down(&self, between: &mut Between, why: &str) {
        self.view.failed(why.to_string());
        while let Waited::Out = self.wait(between, why, None) {}
    }

    /// Lets time pass with no program, and refuses calls with `why` meanwhile.
    fn wait(&self, between: &mut Between, why: &str, time: Option<Duration>) -> Waited {
        let until = time.map(|time| clock::machine_now() + time);
        loop {
            let told = self.mail.told().pop_front();
            match told {
                Some(Told::Closing { .. }) => return Waited::Closed,
                Some(Told::Call { id, .. }) => {
                    let end = CallEnd::Refused(why.to_string());
                    let answers = vec![Answer { id, end }];
                    self.view.update(Update { answers, ..Update::default() });
                }
                Some(Told::Resized(size)) => between.size = Some(size),
                Some(Told::OnScreen(on_screen)) => between.on_screen = on_screen,
                Some(_) => {}
                None => {
                    let left =
                        until.map(|until| until.saturating_duration_since(clock::machine_now()));
                    if left == Some(Duration::ZERO) {
                        return Waited::Out;
                    }
                    self.sleep(left);
                }
            }
        }
    }
}

/// How long to wait before the next start, or none when it is not to be started again by itself.
fn starts_after(quick_exits: usize) -> Option<Duration> {
    (quick_exits < MOST_QUICK_EXITS).then(|| RESTARTS_AFTER[quick_exits.saturating_sub(1)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_quick_exit_makes_the_next_start_wait_longer_until_there_is_none() {
        let waits = |quick_exits| starts_after(quick_exits).map(|after| after.as_secs());
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(waits),
            [1, 1, 2, 4, 8].map(Some).into_iter().chain([None]).collect::<Vec<_>>()[..]
        );
    }
}
