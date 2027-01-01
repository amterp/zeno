use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::file_ref::FileRef;
use zeno_lua::host::{EXEC_WORKERS, Exec, ExecId, ExecResult, IoFailure, PluginIdentity};
use zeno_lua::spawn_output::StdoutMatch;

use super::{ToWorker, WorkerSender};
use crate::clock;
use crate::programs::{self, Environment, Login};
use crate::work::{Ended, Run, Ticket, Work};

/// How many of the workers are kept for plugins that have no program running, so that one plugin's
/// stuck programs leave the others room.
const KEPT_FOR_IDLE: usize = 2;
/// How many programs of one plugin may wait their turn.
const MAX_WAITING: usize = 256;

pub(super) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    login: Arc<Login>,
    probe: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    sender: WorkerSender,
    elsewhere: Elsewhere,
}

/// The programs under way on other machines, which take none of the workers. Dropping a ticket
/// ends its program.
type Elsewhere = Arc<Mutex<HashMap<ExecId, (PluginIdentity, Ticket)>>>;

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    /// What waits its turn, oldest first.
    waiting: VecDeque<(PluginIdentity, Job)>,
    running: HashMap<ExecId, Running>,
    workers: usize,
    stopping: bool,
}

struct Running {
    plugin: PluginIdentity,
    cancelled: Arc<AtomicBool>,
}

impl Running {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

struct Job {
    id: ExecId,
    run: programs::Run,
    cancelled: Arc<AtomicBool>,
}

impl Pool {
    pub(super) fn start(sender: &WorkerSender, login: Arc<Login>) -> Self {
        let inherited: Environment = std::env::vars_os().collect();
        let probe = programs::probe_login_in_background(inherited, &login);
        let shared = Arc::new(Shared::default());
        let mut workers = Vec::with_capacity(EXEC_WORKERS);
        for worker in 0..EXEC_WORKERS {
            let shared = Arc::clone(&shared);
            let sender = sender.clone();
            let login = Arc::clone(&login);
            match thread::Builder::new().name(format!("plugin-exec-{worker}")).spawn(move || {
                while let Some((plugin, mut job)) = shared.next() {
                    log::info("plugin.exec.started", exec_fields(&plugin, job.id));
                    job.run.environment = login.environment();
                    // Neither the wait for its turn nor the login shell's counts toward its limit.
                    job.run.started = clock::machine_now();
                    let result =
                        programs::execute(&mut job.run, &|| job.cancelled.load(Ordering::Acquire));
                    shared.ended(job.id);
                    log_exec_ended(&plugin, job.id, &result);
                    let _ = sender.send(ToWorker::ExecFinished { id: job.id, result });
                }
            }) {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    log::warn("plugin.exec.no_worker", fields! { "error" => error });
                    break;
                }
            }
        }
        poison::lock(&shared.state, "plugin.exec").workers = workers.len();
        shared.ready.notify_all();
        let (sender, elsewhere) = (sender.clone(), Elsewhere::default());
        Self { shared, workers, login, probe, sender, elsewhere }
    }

    pub(super) fn set_environment(&self, environment: Environment) {
        self.login.answer(Some(environment), true);
    }

    pub(super) fn login(&self) -> Arc<Login> {
        Arc::clone(&self.login)
    }

    pub(super) fn submit(
        &self,
        plugin: &PluginIdentity,
        id: ExecId,
        request: Exec,
    ) -> Result<(), IoFailure> {
        let matcher = request.pattern.as_deref().map(StdoutMatch::new).transpose()?;
        if self.workers.is_empty() {
            return Err(IoFailure::new("exec_unavailable"));
        }
        let run = programs::Run {
            request,
            matcher,
            // The worker fills it in, once the login probe has answered.
            environment: Arc::default(),
            started: clock::machine_now(),
        };
        let job = Job { id, run, cancelled: Arc::default() };
        poison::lock(&self.shared.state, "plugin.exec").add(plugin, job)?;
        self.shared.ready.notify_one();
        Ok(())
    }

    /// Runs a program in `directory`, on another machine.
    pub(super) fn submit_elsewhere(
        &self,
        work: &Work,
        plugin: &PluginIdentity,
        id: ExecId,
        directory: &FileRef,
        request: Exec,
    ) -> Result<(), IoFailure> {
        // The program may end before its ticket is kept, so its end waits for the lock.
        let mut elsewhere = poison::lock(&self.elsewhere, "plugin.exec.elsewhere");
        if elsewhere.values().filter(|(waits, _)| waits == plugin).count() >= MAX_WAITING {
            return Err(IoFailure::new("exec_limit"));
        }
        log::info("plugin.exec.started", exec_fields(plugin, id));
        let ended: Ended = {
            let (plugin, sender) = (plugin.clone(), self.sender.clone());
            let elsewhere = Arc::clone(&self.elsewhere);
            Box::new(move |result| {
                let ticket = poison::lock(&elsewhere, "plugin.exec.elsewhere").remove(&id);
                if ticket.is_some() {
                    log_exec_ended(&plugin, id, &result);
                    let _ = sender.send(ToWorker::ExecFinished { id, result });
                }
            })
        };
        let run = Run::of_state(plugin, id.state());
        elsewhere.insert(id, (plugin.clone(), work.exec(&run, directory, request, ended)));
        Ok(())
    }

    pub(super) fn cancel(&self, ids: &[ExecId]) {
        poison::lock(&self.elsewhere, "plugin.exec.elsewhere").retain(|id, _| !ids.contains(id));
        poison::lock(&self.shared.state, "plugin.exec").cancel(ids);
        // A plugin may run others at once, before those of its that were cancelled have ended.
        self.shared.ready.notify_all();
    }
}

impl State {
    fn add(&mut self, plugin: &PluginIdentity, job: Job) -> Result<(), IoFailure> {
        if self.waiting.iter().filter(|(waits, _)| waits == plugin).count() >= MAX_WAITING {
            return Err(IoFailure::new("exec_limit"));
        }
        self.waiting.push_back((plugin.clone(), job));
        Ok(())
    }

    /// Forgets those that wait and marks those that run, in one step: a plugin turned off must not
    /// have one that waits start in the place of one just cancelled.
    fn cancel(&mut self, ids: &[ExecId]) {
        self.waiting.retain(|(_, job)| !ids.contains(&job.id));
        for id in ids {
            if let Some(job) = self.running.get(id) {
                job.cancelled.store(true, Ordering::Release);
            }
        }
    }

    /// Whether a program of `plugin`, which may run `concurrency` at once, may start now.
    fn has_room(&self, plugin: &PluginIdentity, concurrency: usize) -> bool {
        let own = || self.running.values().filter(|job| &job.plugin == plugin);
        let kept = if own().next().is_some() { KEPT_FOR_IDLE } else { 0 };
        self.running.len() + kept < self.workers
            && own().filter(|job| !job.is_cancelled()).count() < concurrency
    }

    /// Whether the Lua state that asked for `job` may run it beside those it has running.
    fn its_state_has_room(&self, job: &Job) -> bool {
        job.run.request.state_concurrency.is_none_or(|most| {
            let running = self
                .running
                .iter()
                .filter(|(id, running)| id.is_of_the_state_of(job.id) && !running.is_cancelled());
            running.count() < most
        })
    }

    /// Starts the program that has waited longest among those with room.
    fn start(&mut self) -> Option<(PluginIdentity, Job)> {
        let at = self.waiting.iter().position(|(plugin, job)| {
            self.has_room(plugin, job.run.request.concurrency) && self.its_state_has_room(job)
        })?;
        let (plugin, job) = self.waiting.remove(at)?;
        let running = Running { plugin: plugin.clone(), cancelled: Arc::clone(&job.cancelled) };
        self.running.insert(job.id, running);
        Some((plugin, job))
    }
}

impl Shared {
    fn next(&self) -> Option<(PluginIdentity, Job)> {
        let mut state = poison::lock(&self.state, "plugin.exec");
        while !state.stopping {
            if let Some(started) = state.start() {
                return Some(started);
            }
            state = poison::recover(self.ready.wait(state), "plugin.exec");
        }
        None
    }

    fn ended(&self, id: ExecId) {
        poison::lock(&self.state, "plugin.exec").running.remove(&id);
        // Whichever worker is free may be asked for what waited behind this one.
        self.ready.notify_all();
    }
}

fn exec_fields(plugin: &PluginIdentity, id: ExecId) -> BTreeMap<String, String> {
    let source = plugin.source.split(':').next().unwrap_or_default();
    fields! { "plugin" => plugin.name, "source" => source, "exec_id" => id }
}

fn log_exec_ended(plugin: &PluginIdentity, id: ExecId, result: &ExecResult) {
    let mut record = exec_fields(plugin, id);
    record.insert("duration_ms".into(), result.duration_ms.to_string());
    if result.timed_out {
        let mut timeout = record.clone();
        timeout.extend(fields! {
            "impact" => "the exec could not finish before its deadline",
            "check" => "the program's runtime and the exec timeout",
        });
        log::warn("plugin.exec.timeout", timeout);
    }
    record.insert("ok".into(), result.ok().to_string());
    if let Some(exit_code) = result.exit_code {
        record.insert("exit_code".into(), exit_code.to_string());
    }
    if let Some(signal) = result.signal {
        record.insert("signal".into(), signal.to_string());
    }
    if let Some(failure) = &result.failure {
        record.insert("reason".into(), failure.reason.into());
    }
    log::info("plugin.exec.ended", record);
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut state = poison::lock(&self.shared.state, "plugin.exec");
            state.stopping = true;
            state.waiting.clear();
            for job in state.running.values() {
                job.cancelled.store(true, Ordering::Release);
            }
        }
        self.shared.ready.notify_all();
        // The login shell's process group would outlive a daemon that stopped without it, and
        // a worker waiting for its answer would hold up the stop.
        let probe = self.probe.take().map(|(probe, cancelled)| {
            cancelled.store(true, Ordering::Release);
            probe
        });
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        if let Some(probe) = probe {
            let _ = probe.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use zeno_lua::crew::StateId;
    use zeno_lua::host::{PANE_EXEC_CONCURRENCY, PluginId, ProgramId};
    use zeno_lua::testing::program;

    fn job(number: u64) -> Job {
        let run = programs::Run {
            request: Exec {
                argv: vec!["/usr/bin/true".to_owned()],
                cwd: None,
                directory: None,
                env: BTreeMap::new(),
                stdin: Vec::new(),
                pattern: None,
                timeout: Duration::from_secs(1),
                max_output_bytes: 64,
                concurrency: 2,
                state_concurrency: None,
            },
            matcher: None,
            environment: Arc::default(),
            started: clock::machine_now(),
        };
        Job { id: program(number), run, cancelled: Arc::default() }
    }

    /// The state of eight workers, with `running` programs of each plugin named.
    fn busy_with(running: &[(&str, usize)]) -> State {
        let mut state = State { workers: 8, ..State::default() };
        for (plugin, count) in running {
            for _ in 0..*count {
                let id = program(state.running.len() as u64);
                let running = Running { plugin: named(plugin), cancelled: Arc::default() };
                state.running.insert(id, running);
            }
        }
        state
    }

    fn named(plugin: &str) -> PluginIdentity {
        PluginIdentity::named(PluginId::new(plugin).unwrap())
    }

    #[test]
    fn exec_cancellation_releases_plugin_capacity_before_the_worker() {
        let state = busy_with(&[("subject", 1)]);
        assert!(!state.has_room(&named("subject"), 1));
        state.running[&program(0)].cancelled.store(true, Ordering::Release);
        assert!(state.has_room(&named("subject"), 1));
        assert!(!busy_with(&[("other", 8)]).has_room(&named("subject"), 1));
    }

    #[test]
    fn two_exec_workers_are_kept_for_plugins_with_nothing_running() {
        assert!(busy_with(&[("greedy", 5)]).has_room(&named("greedy"), 8));
        let state = busy_with(&[("greedy", 6)]);
        assert!(!state.has_room(&named("greedy"), 8));
        assert!(state.has_room(&named("other"), 8));
        assert!(busy_with(&[("greedy", 6), ("other", 1)]).has_room(&named("third"), 8));
    }

    #[test]
    fn programs_start_in_the_order_they_were_asked_for_past_a_plugin_that_has_to_wait() {
        let mut state = State { workers: 8, ..State::default() };
        for (id, plugin) in (0..).zip(["busy", "busy", "busy", "busy", "other"]) {
            state.add(&named(plugin), job(id)).unwrap();
        }
        let started = |state: &mut State| state.start().map(|(_, job)| job.id);
        assert_eq!(
            [(); 4].map(|()| started(&mut state)),
            [Some(0), Some(1), Some(4), None].map(|id| id.map(program))
        );
        state.running.remove(&program(1));
        assert_eq!([(); 2].map(|()| started(&mut state)), [Some(program(2)), None]);
    }

    #[test]
    fn a_pane_runs_two_programs_at_once_and_leaves_its_plugins_other_panes_room() {
        let mut state = State { workers: 8, ..State::default() };
        let (first, second) = (StateId::for_test(1), StateId::for_test(2));
        let ids = [first, first, first, second].map(ProgramId::next);
        for id in ids {
            let mut of_a_pane = job(0);
            of_a_pane.id = id;
            of_a_pane.run.request.concurrency = 8;
            of_a_pane.run.request.state_concurrency = Some(PANE_EXEC_CONCURRENCY);
            state.add(&named("browser"), of_a_pane).unwrap();
        }
        let started = |state: &mut State| state.start().map(|(_, job)| job.id);
        assert_eq!(
            [(); 4].map(|()| started(&mut state)),
            [Some(ids[0]), Some(ids[1]), Some(ids[3]), None]
        );
        state.cancel(&ids[..1]);
        assert_eq!(started(&mut state), Some(ids[2]));
    }

    #[test]
    fn a_program_cancelled_with_the_one_it_waits_for_never_starts() {
        let mut state = State { workers: 8, ..State::default() };
        for id in [0, 1] {
            let mut one_at_a_time = job(id);
            one_at_a_time.run.request.concurrency = 1;
            state.add(&named("off"), one_at_a_time).unwrap();
        }
        assert_eq!(state.start().map(|(_, job)| job.id), Some(program(0)));
        state.cancel(&[0, 1].map(program));
        assert!(state.running[&program(0)].cancelled.load(Ordering::Acquire));
        assert!(state.start().is_none());
    }

    #[test]
    fn a_plugin_with_too_many_programs_waiting_is_refused_and_another_is_not() {
        let mut state = State::default();
        for id in 0..MAX_WAITING as u64 {
            state.add(&named("endless"), job(id)).unwrap();
        }
        assert_eq!(state.add(&named("endless"), job(1_000)).unwrap_err().reason, "exec_limit");
        assert!(state.add(&named("other"), job(1_001)).is_ok());
    }
}
