//! SSH links configured by the app and owned by the daemon it runs on.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeno_api as api;
use zeno_core::diagnostics::{log, poison};
use zeno_core::{fields, reconnect};
use zeno_daemon_client::directory_sync::{self, Synced};
use zeno_daemon_client::{environment, install::Carried, launch::Reached, remote};
use zeno_daemon_proto as proto;
use zeno_ssh::{
    Failure, FailureKind, Forward, Lease, Remote, Report, State, TrafficConnection, Tunnel,
};

use crate::clock;
use crate::forwards::{self, CurrentLink};
use crate::messages::peer;
use crate::session::{HANDING_OVER, Reply, Shared};

mod harness_watch;
pub(crate) use harness_watch::HarnessWatch;

#[derive(Debug)]
pub(crate) struct MachineLinks {
    path: PathBuf,
    socket: PathBuf,
    state: Mutex<Configured>,
    incoming: Mutex<Incoming>,
}

#[derive(Debug, Default)]
struct Configured {
    saved: Option<Saved>,
    workers: BTreeMap<String, Arc<Worker>>,
    forwards: forwards::Table,
    adding_forwards: Vec<Arc<PendingForward>>,
    paused: bool,
}

type ForwardResult = Result<proto::ForwardEntry, String>;

#[derive(Debug)]
struct PendingForward {
    worker: Arc<Worker>,
    spec: proto::ForwardSpec,
    result: Mutex<Option<ForwardResult>>,
    finished: Condvar,
}

impl PendingForward {
    fn wait(&self) -> ForwardResult {
        let result = poison::lock(&self.result, "pending SSH forward");
        let result = self
            .finished
            .wait_while(result, |result| result.is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        result.clone().expect("SSH forward setup finished")
    }
}

#[derive(Debug, Default)]
struct Incoming {
    listeners: Vec<Weak<forwards::ServingLease>>,
    adding: usize,
    generation: u64,
    paused: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
struct Saved {
    machines: Vec<proto::SshMachine>,
    assets: proto::SshAssets,
    #[serde(default)]
    suspended: BTreeSet<String>,
}

pub(crate) struct HumanClaim {
    pub(crate) coordinator: bool,
}

impl MachineLinks {
    pub(crate) fn beside(socket: &Path) -> MachineLinks {
        let path = socket.with_extension("links.json");
        let saved = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(saved) => Some(saved),
                Err(error) => {
                    log::warn("machine_links.invalid", fields! { "error" => error });
                    None
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                log::warn("machine_links.unreadable", fields! { "error" => error });
                None
            }
        };
        MachineLinks {
            path,
            socket: socket.to_path_buf(),
            state: Mutex::new(Configured { saved, ..Configured::default() }),
            incoming: Mutex::new(Incoming::default()),
        }
    }

    pub(crate) fn human_claim(&self, shared: &Shared) -> Option<HumanClaim> {
        let state = poison::lock(&self.state, "machine links");
        let saved = state.saved.as_ref()?;
        let attended = shared.lock().attended();
        (attended || crate::messages::human_home_is_here(shared))
            .then_some(HumanClaim { coordinator: !saved.machines.is_empty() })
    }

    /// Whether an app has given this daemon its SSH configuration, with machines in it or
    /// none. An app gives it to one local daemon, which is what makes that daemon the
    /// workstation's (`crate::workspace`).
    pub(crate) fn configured(&self) -> bool {
        poison::lock(&self.state, "machine links").saved.is_some()
    }

    /// This machine's end of the link to `name`'s daemon, once that has come up.
    pub(crate) fn local_socket(&self, name: &str) -> Option<String> {
        let state = poison::lock(&self.state, "machine links");
        let worker = state.workers.get(name).filter(|worker| !worker.stopped())?;
        let link = poison::lock(&worker.state, "machine link");
        link.ready.as_ref().map(|ready| ready.local_socket.clone())
    }

    /// Whether `name`'s SSH connection is up now.
    pub(crate) fn is_connected(&self, name: &str) -> bool {
        let state = poison::lock(&self.state, "machine links");
        state.workers.get(name).is_some_and(|worker| {
            let link = poison::lock(&worker.state, "machine link");
            matches!(link.status, api::MachineLinkState::Connected | api::MachineLinkState::TooOld)
        })
    }

    /// Whether `name`'s link is still the one whose near end is `local_socket`.
    pub(crate) fn leads_to(&self, name: &str, local_socket: &str) -> bool {
        let state = poison::lock(&self.state, "machine links");
        state.workers.get(name).is_some_and(|worker| worker.matches_socket(local_socket))
    }

    /// The path `name`'s daemon listens at on its own machine, once its link has come up.
    pub(crate) fn far_socket(&self, name: &str) -> Option<String> {
        let state = poison::lock(&self.state, "machine links");
        let link = poison::lock(&state.workers.get(name)?.state, "machine link");
        link.ready.as_ref().map(|ready| ready.remote_socket.clone())
    }

    /// The way to run work on `name` that moves a lot of bytes, such as a copy or a command with
    /// long output: run it through the lease's [`Remote`], and hold the lease until it is done.
    /// It goes over a second SSH connection, shared by everyone who asks, so that typing in the
    /// machine's panes does not wait behind it. The first to ask waits for a login.
    ///
    /// Fails when the machine is not configured or not connected. Work under way fails when the
    /// machine's link ends, which a daemon handing over its panes does to every link.
    pub(crate) fn lease(&self, name: &str) -> Result<Lease, String> {
        let worker = poison::lock(&self.state, "machine links")
            .workers
            .get(name)
            .cloned()
            .ok_or_else(|| format!("no configured SSH link named {name}"))?;
        let (panes, traffic) = {
            let link = poison::lock(&worker.state, "machine link");
            match (&link.tunnel, &link.traffic) {
                (Some((tunnel, _)), Some(traffic)) => {
                    (tunnel.remote().only_master(), Arc::clone(traffic))
                }
                _ => return Err(format!("{name} is not connected")),
            }
        };
        if !panes.master_answers() {
            return Err(format!("{name} is not connected"));
        }
        Ok(traffic.lease(&panes))
    }

    /// Connects to `name`'s daemon with `dial`, which is given a socket on this machine and
    /// whether the connection is one that `name`'s panes use too. The connection lasts no longer
    /// than the lease returned with it.
    pub(crate) fn dial_beside_panes<T>(
        &self,
        name: &str,
        dial: impl FnOnce(&Path, bool) -> Result<T, String>,
    ) -> Result<(Lease, T), String> {
        let lease = self.lease(name)?;
        let not_connected = || format!("{name} is not connected");
        let dialed = if lease.shares_with_panes() {
            dial(Path::new(&self.local_socket(name).ok_or_else(not_connected)?), true)
        } else {
            let far_socket = self.far_socket(name).ok_or_else(not_connected)?;
            let passage = forwards::Passage::to(lease.remote().clone(), &far_socket)?;
            dial(passage.socket().ok_or_else(not_connected)?, false)
        };
        dialed.map(|dialed| (lease, dialed))
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        poison::lock(&self.state, "machine links").workers.contains_key(name)
    }

    pub(crate) fn configure(shared: &Arc<Shared>, asked: proto::SetMachineLinks) -> Reply {
        match shared.machine_links.set(shared, asked) {
            Ok(()) => Reply::done(),
            Err(detail) => Reply::refused(detail),
        }
    }

    fn set(&self, shared: &Arc<Shared>, asked: proto::SetMachineLinks) -> Result<(), String> {
        validate(&asked.machines)?;
        let saved = Saved {
            machines: asked.machines,
            assets: asked.assets.unwrap_or_default(),
            suspended: BTreeSet::new(),
        };
        let mut state = poison::lock(&self.state, "machine links");
        if state.paused {
            return Err(HANDING_OVER.to_string());
        }
        if state.saved.as_ref() != Some(&saved) {
            self.save(&mut state, saved)?;
        }
        let retired =
            self.reconcile(shared, &mut state, |worker| asked.retry_refused && worker.is_refused());
        Self::sync_connected(shared, &state, Sync::All);
        drop(state);
        drop(retired);
        self.resume_forwards();
        crate::session::workspace::publish(shared);
        Ok(())
    }

    /// Syncs the harness directories again to every managed machine already reached, each on a
    /// thread of its own, so that turning `sync_harnesses` on or off, or saving the config file
    /// after changing a harness directory, reaches them without a reconnect. A machine not yet
    /// reached is synced when it is, before its daemon is started or adopted.
    fn sync_connected(shared: &Arc<Shared>, state: &Configured, scope: Sync) {
        for worker in state.workers.values() {
            if poison::lock(&worker.state, "machine link").far.is_none() {
                continue;
            }
            worker.resync_later(shared, scope);
        }
    }

    pub(crate) fn watch_harnesses(shared: &Arc<Shared>, watch: &mut HarnessWatch) {
        let links = &shared.machine_links;
        let root = links.harnesses();
        if watch.changed(root.as_deref()) {
            let state = poison::lock(&links.state, "machine links");
            let configured =
                state.saved.as_ref().and_then(|saved| saved.assets.harnesses.as_deref());
            if !state.paused && root.as_deref() == configured.map(Path::new) {
                Self::sync_connected(shared, &state, Sync::Harnesses);
            }
        }
    }

    fn save(&self, state: &mut Configured, saved: Saved) -> Result<(), String> {
        let bytes = serde_json::to_vec(&saved).map_err(|error| error.to_string())?;
        crate::persist::write(&self.path, &bytes)
            .map_err(|error| format!("could not keep the SSH configuration: {error}"))?;
        state.saved = Some(saved);
        Ok(())
    }

    pub(crate) fn get(&self, asked: &proto::GetMachineLink) -> Reply {
        let name = &asked.name;
        let state = poison::lock(&self.state, "machine links");
        let Some(worker) = state.workers.get(name) else {
            return Reply::not_there(format!("no configured SSH link named {name}"));
        };
        if asked.expected.as_ref().is_some_and(|expected| *expected != worker.machine) {
            return Reply::refused(format!(
                "the local daemon has a different configuration for {name}"
            ));
        }
        let state = poison::lock(&worker.state, "machine link");
        match &state.ready {
            Some(ready) if !worker.is_refused() => Reply {
                detail: Some(Box::new(proto::answer::Detail::MachineLink(ready.clone()))),
                ..Reply::done()
            },
            _ if state.detail.is_empty() => Reply {
                detail: Some(Box::new(proto::answer::Detail::MachineLink(
                    proto::MachineLinkInfo::default(),
                ))),
                ..Reply::done()
            },
            _ => Reply::refused(state.detail.clone()),
        }
    }

    pub(crate) fn list(&self) -> Reply {
        let links = poison::lock(&self.state, "machine links")
            .workers
            .values()
            .map(|worker| worker.described())
            .collect();
        Reply {
            detail: Some(Box::new(proto::answer::Detail::MachineLinks(proto::MachineLinks {
                links,
            }))),
            ..Reply::done()
        }
    }

    /// Gives the machine a new worker, whatever the old one was doing: holding a connection,
    /// waiting to try again, or stopped by a refused login.
    pub(crate) fn reconnect(shared: &Arc<Shared>, name: &str) -> Reply {
        let links = &shared.machine_links;
        let mut state = poison::lock(&links.state, "machine links");
        if state.paused {
            return Reply::refused(HANDING_OVER);
        }
        if !state.workers.contains_key(name) {
            return Reply::not_there(format!("no configured SSH link named {name}"));
        }
        log::info("machine_links.reconnecting", fields! { "machine" => name });
        let retired = links.reconcile(shared, &mut state, |worker| worker.machine.name == name);
        drop(state);
        drop(retired);
        links.resume_forwards();
        Reply::done()
    }

    pub(crate) fn stop_linked_daemon(&self, asked: &proto::StopLinkedDaemon) -> Reply {
        let worker = {
            let mut state = poison::lock(&self.state, "machine links");
            if state.paused {
                return Reply::refused(HANDING_OVER);
            }
            let Some((worker, mut saved)) = state
                .workers
                .get(&asked.name)
                .zip(state.saved.clone())
                .map(|(worker, saved)| (Arc::clone(worker), saved))
            else {
                return Reply::not_there(format!("no configured SSH link named {}", asked.name));
            };
            if !worker.matches_socket(&asked.local_socket) {
                return Reply::refused(
                    "the configured SSH link changed before its daemon could be stopped",
                );
            }
            if saved.suspended.insert(asked.name.clone())
                && let Err(reason) = self.save(&mut state, saved)
            {
                return Reply::refused(reason);
            }
            worker.suppress_start.store(true, Ordering::Release);
            worker
        };
        if let Err(reason) = worker.stop_far(&asked.local_socket) {
            return Reply::refused(reason);
        }
        Reply::done()
    }

    pub(crate) fn forward(&self, asked: proto::ForwardRequest) -> Reply {
        use proto::forward_request::Action;

        match asked.action {
            Some(Action::List(list)) => {
                let state = poison::lock(&self.state, "machine links");
                forwards::listed(state.forwards.list(list.machine.as_deref()))
            }
            Some(Action::Add(spec)) => self.add_forward(spec, || Ok(())),
            Some(Action::Remove(id)) => {
                let removed = {
                    let mut state = poison::lock(&self.state, "machine links");
                    if state.paused {
                        return Reply::refused(HANDING_OVER);
                    }
                    state.forwards.remove(&id)
                };
                if removed.is_some() {
                    drop(removed);
                    Reply::done()
                } else {
                    Reply::not_there(format!("no SSH forward named {id}"))
                }
            }
            None => Reply::unsupported(),
        }
    }

    /// Makes the forward for `spec`, or answers with the one there already. `still_wanted` is asked
    /// once a new one is set up and before anything else can list it, share it or hand it to
    /// another daemon. An error from it drops the forward, and is the answer.
    pub(crate) fn add_forward(
        &self,
        mut spec: proto::ForwardSpec,
        still_wanted: impl FnOnce() -> Result<(), String>,
    ) -> Reply {
        let pending = {
            let mut state = poison::lock(&self.state, "machine links");
            if state.paused {
                return Reply::refused(HANDING_OVER);
            }
            let Some(worker) = state.workers.get(&spec.machine).cloned() else {
                return Reply::not_there(format!("no configured SSH link named {}", spec.machine));
            };
            if let Some(socket) = spec.expected_daemon_socket.take() {
                if !worker.matches_socket(&socket) {
                    return Reply::refused(
                        "the SSH link changed while discovering the pane's port",
                    );
                }
                if !spec.reverse
                    && let Some(existing) = state.forwards.open_port(&spec)
                {
                    return forwards::reused(existing);
                }
            }
            if let Some(existing) = state.forwards.matching(&spec) {
                return forwards::reused(existing);
            }
            if let Some(pending) = state
                .adding_forwards
                .iter()
                .find(|pending| Arc::ptr_eq(&pending.worker, &worker) && pending.spec == spec)
                .cloned()
            {
                drop(state);
                return match pending.wait() {
                    Ok(entry) => forwards::reused(entry),
                    Err(why) => Reply::refused(why),
                };
            }
            if state.forwards.len() + state.adding_forwards.len() >= forwards::MAX_FORWARDS {
                return Reply::refused(
                    "too many SSH forwards. Use `zeno forward list` and `zeno forward remove ID` to close an unused forward",
                );
            }
            let pending = Arc::new(PendingForward {
                worker,
                spec,
                result: Mutex::new(None),
                finished: Condvar::new(),
            });
            state.adding_forwards.push(Arc::clone(&pending));
            pending
        };
        let result = self.setup_forward(&pending, still_wanted);
        *poison::lock(&pending.result, "pending SSH forward") = Some(result.clone());
        pending.finished.notify_all();
        forward_reply(result)
    }

    fn setup_forward(
        &self,
        pending: &Arc<PendingForward>,
        still_wanted: impl FnOnce() -> Result<(), String>,
    ) -> ForwardResult {
        let PendingForward { worker, spec, .. } = pending.as_ref();
        let prepared =
            forwards::Forward::prepare(worker.machine.clone(), spec.clone(), worker.forward_link())
                .and_then(|forward| still_wanted().map(|()| forward));
        let mut state = poison::lock(&self.state, "machine links");
        state.adding_forwards.retain(|entry| !Arc::ptr_eq(entry, pending));
        if state.paused
            || !state.workers.get(&spec.machine).is_some_and(|current| Arc::ptr_eq(current, worker))
        {
            drop(state);
            return Err("the machine's SSH link changed while the forward was starting".into());
        }
        let forward = prepared?;
        let entry = forward.entry();
        if state.forwards.contains(&entry.id) {
            drop(state);
            return Err("could not allocate a forward ID, please try again".into());
        }
        state.forwards.insert(entry.id.clone(), forward);
        Ok(entry)
    }

    fn resume_forwards(&self) {
        let mut state = poison::lock(&self.state, "machine links");
        if !state.paused {
            let Configured { workers, forwards, .. } = &mut *state;
            forwards.resume(|machine| workers.get(&machine.name).map(Worker::forward_link));
        }
    }

    pub(crate) fn hold_reverse_listener(
        &self,
        asked: &proto::ForwardLeaseRequest,
        connection: &UnixStream,
    ) -> Result<Arc<forwards::ServingLease>, String> {
        let connection = connection.try_clone().map_err(|error| error.to_string())?;
        let generation = {
            let mut incoming = poison::lock(&self.incoming, "incoming SSH forwards");
            if incoming.paused {
                return Err(HANDING_OVER.into());
            }
            incoming.listeners.retain(|lease| lease.strong_count() != 0);
            if incoming.listeners.len() + incoming.adding >= forwards::MAX_FORWARDS {
                return Err("this daemon already holds too many reverse listeners".into());
            }
            incoming.adding += 1;
            incoming.generation
        };
        let lease = forwards::ServingLease::bind(asked, connection).map(Arc::new);
        let mut incoming = poison::lock(&self.incoming, "incoming SSH forwards");
        incoming.adding -= 1;
        if incoming.generation != generation {
            return Err(HANDING_OVER.into());
        }
        let lease = lease?;
        incoming.listeners.push(Arc::downgrade(&lease));
        Ok(lease)
    }

    pub(crate) fn start(shared: &Arc<Shared>) {
        let links = &shared.machine_links;
        let mut state = poison::lock(&links.state, "machine links");
        state.paused = false;
        poison::lock(&links.incoming, "incoming SSH forwards").paused = false;
        let retired = links.reconcile(shared, &mut state, |_| false);
        drop(state);
        drop(retired);
        links.resume_forwards();
    }

    pub(crate) fn pause(&self) {
        let mut state = poison::lock(&self.state, "machine links");
        state.paused = true;
        let listeners = {
            let mut incoming = poison::lock(&self.incoming, "incoming SSH forwards");
            incoming.paused = true;
            incoming.generation = incoming.generation.wrapping_add(1);
            std::mem::take(&mut incoming.listeners)
        };
        let retired = state.forwards.pause();
        let workers = std::mem::take(&mut state.workers);
        drop(state);
        for lease in listeners.into_iter().filter_map(|lease| lease.upgrade()) {
            lease.close();
        }
        for worker in workers.into_values() {
            worker.stop();
        }
        drop(retired);
    }

    pub(crate) fn forwards_for_handoff(&self) -> proto::handoff::ForwardTable {
        poison::lock(&self.state, "machine links").forwards.carried()
    }

    pub(crate) fn adopt_forwards(
        &self,
        handed: proto::handoff::ForwardTable,
    ) -> Result<(), String> {
        let mut state = poison::lock(&self.state, "machine links");
        let machines = state.saved.as_ref().map_or(&[][..], |saved| saved.machines.as_slice());
        state.forwards = forwards::Table::from_handoff(handed, machines)?;
        Ok(())
    }

    fn reconcile(
        &self,
        shared: &Arc<Shared>,
        state: &mut Configured,
        reopens: impl Fn(&Worker) -> bool,
    ) -> Vec<forwards::Running> {
        let Some(saved) = &state.saved else { return Vec::new() };
        let replaced: BTreeSet<_> = state
            .workers
            .values()
            .filter(|worker| {
                reopens(worker)
                    || saved.suspended.contains(&worker.machine.name)
                        != worker.suppress_start.load(Ordering::Acquire)
            })
            .map(|worker| worker.machine.name.clone())
            .collect();
        let retired = state.forwards.reconcile(&saved.machines, |name| replaced.contains(name));
        state.workers.retain(|name, worker| {
            let same = saved.machines.contains(&worker.machine);
            if same && !replaced.contains(name) {
                return true;
            }
            worker.stop();
            if !same {
                shared.api.linked.remove_link(&shared.api, name);
            }
            false
        });

        for machine in &saved.machines {
            if state.workers.contains_key(&machine.name) {
                continue;
            }
            let worker =
                Arc::new(Worker::new(machine.clone(), saved.suspended.contains(&machine.name)));
            worker.report(shared, api::MachineLinkState::Connecting, String::new());
            state.workers.insert(machine.name.clone(), Arc::clone(&worker));
            let serving = Arc::clone(shared);
            let running = Arc::clone(&worker);
            let socket = self.socket.clone();
            let launched = std::thread::Builder::new()
                .name(format!("ssh-{}", machine.name))
                .spawn(move || running.run(&serving, &socket));
            if let Err(error) = launched {
                worker.report(shared, api::MachineLinkState::Unreachable, error.to_string());
            }
        }
        retired
    }

    fn assets(&self) -> Carried {
        let state = poison::lock(&self.state, "machine links");
        let assets = state.saved.as_ref().map(|saved| &saved.assets);
        Carried {
            linux: assets.and_then(|assets| assets.linux.as_deref()).map(PathBuf::from),
            mac: assets.and_then(|assets| assets.mac.as_deref()).map(PathBuf::from),
            mac_cli: assets.and_then(|assets| assets.mac_cli.as_deref()).map(PathBuf::from),
            data: assets.and_then(|assets| assets.data.as_deref()).map(PathBuf::from),
            extras: assets.and_then(|assets| assets.extras.as_deref()).map(PathBuf::from),
        }
    }

    /// This machine's harness directories to copy to each managed machine, when the app said to.
    fn harnesses(&self) -> Option<PathBuf> {
        let state = poison::lock(&self.state, "machine links");
        state.saved.as_ref().and_then(|saved| saved.assets.harnesses.as_deref()).map(PathBuf::from)
    }

    /// Where this machine's installed packages are, whose harness directories go to each
    /// managed machine.
    fn packages(&self) -> Option<PathBuf> {
        let state = poison::lock(&self.state, "machine links");
        state.saved.as_ref().and_then(|saved| saved.assets.packages.as_deref()).map(PathBuf::from)
    }
}

/// The run log's words for one kind of directory sync.
struct SyncLogs {
    left_out: &'static str,
    left_out_impact: &'static str,
    synced: &'static str,
    removed: &'static str,
    unsynced: &'static str,
    unsynced_impact: &'static str,
}

const HARNESS_LOGS: SyncLogs = SyncLogs {
    left_out: "machine_links.harness_not_synced",
    left_out_impact: "that harness is not detected or installable on that machine from this one's \
                      directory",
    synced: "machine_links.harnesses_synced",
    removed: "machine_links.harnesses_removed",
    unsynced: "machine_links.harnesses_unsynced",
    unsynced_impact: "that machine detects with the harness directories it already had; its \
                      panes are unaffected",
};

const PACKAGE_LOGS: SyncLogs = SyncLogs {
    left_out: "machine_links.package_harness_not_synced",
    left_out_impact: "that package's harness is not detected or installable on that machine",
    synced: "machine_links.packages_synced",
    removed: "machine_links.packages_removed",
    unsynced: "machine_links.packages_unsynced",
    unsynced_impact: "that machine detects with the package harness directories it already had; \
                      its panes are unaffected",
};

fn validate(machines: &[proto::SshMachine]) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for machine in machines {
        zeno_core::config::validate_ssh_daemon(
            &machine.name,
            &machine.host,
            machine.socket.as_deref(),
        )?;
        if !names.insert(&machine.name) {
            return Err(format!("{} is a repeated SSH machine id", machine.name));
        }
    }
    Ok(())
}

#[derive(Debug)]
struct Worker {
    machine: proto::SshMachine,
    stop: Arc<AtomicBool>,
    refused: AtomicBool,
    suppress_start: AtomicBool,
    launching: Mutex<()>,
    /// Held by a sync of the harness directories, apart from `launching`: reading them can hang
    /// on a mount that stalls, and that must not keep a far daemon from being started.
    syncing: Mutex<()>,
    state: Mutex<LinkState>,
}

#[derive(Debug, Default)]
struct LinkState {
    status: api::MachineLinkState,
    detail: String,
    ready: Option<proto::MachineLinkInfo>,
    /// The managed machine this link reached, and where its install is there: what a sync of
    /// the harness directories writes through. None for a link to a socket somebody named.
    far: Option<(Remote, remote::Installed)>,
    /// The machine's second connection, for copies and command output.
    traffic: Option<Arc<TrafficConnection>>,
    // The master must end before its claim is released.
    tunnel: Option<(Tunnel, File)>,
    resync_requested: Option<Sync>,
    resync_running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sync {
    Harnesses,
    All,
}

fn forward_reply(result: ForwardResult) -> Reply {
    match result {
        Ok(entry) => forwards::listed(vec![entry]),
        Err(why) => Reply::refused(why),
    }
}

impl Worker {
    fn forward_link(self: &Arc<Self>) -> CurrentLink {
        let worker = Arc::downgrade(self);
        Arc::new(move || {
            let worker = worker.upgrade()?;
            let state = poison::lock(&worker.state, "machine link");
            let (tunnel, _) = state.tunnel.as_ref()?;
            Some(forwards::Link {
                remote: tunnel.remote().only_master(),
                daemon_socket: PathBuf::from(tunnel.local_socket_path()),
            })
        })
    }

    fn new(machine: proto::SshMachine, suspended: bool) -> Worker {
        Worker {
            machine,
            stop: Arc::new(AtomicBool::new(false)),
            refused: AtomicBool::new(false),
            suppress_start: AtomicBool::new(suspended),
            launching: Mutex::new(()),
            syncing: Mutex::new(()),
            state: Mutex::new(LinkState::default()),
        }
    }

    fn is_refused(&self) -> bool {
        self.refused.load(Ordering::Acquire)
    }

    fn stop(&self) {
        let (traffic, tunnel) = {
            let mut state = poison::lock(&self.state, "machine link");
            self.stop.store(true, Ordering::Release);
            (state.traffic.take(), state.tunnel.take())
        };
        if let Some(traffic) = traffic {
            traffic.close();
        }
        drop(tunnel);
    }

    fn described(&self) -> proto::MachineLinkStatus {
        let state = poison::lock(&self.state, "machine link");
        let tunnel = state.tunnel.as_ref().map(|(tunnel, _)| tunnel);
        let path = |of: fn(&Tunnel) -> &str| tunnel.map(of).unwrap_or_default().to_string();
        let interfaces = tunnel.and_then(Tunnel::interfaces);
        proto::MachineLinkStatus {
            name: self.machine.name.clone(),
            host: self.machine.host.clone(),
            state: state
                .status
                .as_str_name()
                .trim_start_matches("MACHINE_LINK_STATE_")
                .to_lowercase(),
            detail: state.detail.clone(),
            local_socket: path(Tunnel::local_socket_path),
            control_socket: path(Tunnel::control_path),
            interface: interfaces.as_ref().map(|on| on.held.clone()),
            preferred_interface: interfaces.map(|on| on.preferred),
        }
    }

    fn matches_socket(&self, local_socket: &str) -> bool {
        let state = poison::lock(&self.state, "machine link");
        !self.stopped()
            && state.ready.as_ref().is_some_and(|ready| ready.local_socket == local_socket)
    }

    fn stop_far(&self, local_socket: &str) -> Result<(), String> {
        // A start already in progress finishes before the stop is sent.
        let _launching = poison::lock(&self.launching, "launching a linked daemon");
        if self.stop.load(Ordering::Acquire) {
            return Err("the SSH link was removed before its daemon could be stopped".to_string());
        }
        zeno_daemon_client::launch::stop(Path::new(local_socket), Duration::from_secs(5))
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.is_refused()
    }

    /// The link is up: connected, or too old when the daemon it reaches is from before the oldest
    /// this one links to, which shares none of its panes or groups (`docs/contracts.md`, section
    /// 6.5).
    fn report_linked(&self, shared: &Shared) {
        let speaks = shared.peers.minor_of(&self.machine.name);
        match speaks.filter(|minor| *minor < proto::version::OLDEST_LINKED) {
            Some(minor) => self.report(
                shared,
                api::MachineLinkState::TooOld,
                format!(
                    "its zeno-daemon speaks protocol 1.{minor}, before 1.{}; a newer Zeno \
                     taking its panes over replaces it",
                    proto::version::OLDEST_LINKED
                ),
            ),
            None => self.report(shared, api::MachineLinkState::Connected, String::new()),
        }
    }

    fn report(&self, shared: &Shared, status: api::MachineLinkState, detail: String) {
        let mut state = poison::lock(&self.state, "machine link");
        if self.stopped() {
            return;
        }
        if matches!(
            status,
            api::MachineLinkState::AuthenticationFailed | api::MachineLinkState::HostKeyFailed
        ) {
            self.refused.store(true, Ordering::Release);
        }
        state.status = status;
        state.detail = detail;
        shared.api.linked.set_link(
            &shared.api,
            api::MachineLink {
                name: self.machine.name.clone(),
                state: status.into(),
                detail: state.detail.clone(),
                source: None,
            },
        );
    }

    fn failed(&self, shared: &Shared, why: Failure) {
        let status = match why.kind {
            FailureKind::Authentication => api::MachineLinkState::AuthenticationFailed,
            FailureKind::HostKey => api::MachineLinkState::HostKeyFailed,
            FailureKind::Unreachable => api::MachineLinkState::Unreachable,
        };
        self.report(shared, status, why.detail);
    }

    fn run(self: &Arc<Self>, shared: &Arc<Shared>, socket: &Path) {
        let paths = match Paths::for_link(socket, &self.machine) {
            Ok(paths) => paths,
            Err(problem) => {
                self.report(shared, api::MachineLinkState::Unreachable, problem.to_string());
                return;
            }
        };
        let mut attempts = reconnect::Attempts::new();
        while !self.stopped() {
            match self.connect(shared, &paths) {
                Ok(()) => break,
                Err(why) => {
                    self.failed(shared, why);
                    self.pause(Duration::from_nanos(attempts.failed().after));
                }
            }
        }
    }

    /// Tells windows of trouble with the connection.
    fn trouble_report(self: &Arc<Self>, shared: &Arc<Shared>) -> Report {
        let reporting = Arc::clone(self);
        let api = Arc::downgrade(shared);
        Arc::new(move |status| {
            if let Some(shared) = api.upgrade() {
                match status {
                    State::Refused(why) => reporting.failed(&shared, why),
                    State::Unreachable { detail } => {
                        reporting.report(&shared, api::MachineLinkState::Unreachable, detail);
                    }
                    State::Reachable => {}
                }
            }
        })
    }

    fn connect(self: &Arc<Self>, shared: &Arc<Shared>, paths: &Paths) -> Result<(), Failure> {
        let machine = &self.machine;
        let (far_socket, managed) = if let Some(socket) = &machine.socket {
            (socket.clone(), None)
        } else {
            let environment =
                zeno_ssh::remote_environment_classified(&machine.host, &machine.options)?;
            let installed = remote::Installed::on(&environment)
                .ok_or_else(|| unavailable("SSH answered, but its environment names no home"))?;
            let socket = installed.socket.to_string_lossy().into_owned();
            (socket, Some(Managed { installed, environment }))
        };
        // Asking for the environment can take as long as ssh's connect timeout and cannot be
        // cancelled, so the lock is taken after it, and never by a worker replaced meanwhile.
        if self.stopped() {
            return Ok(());
        }
        let claim = paths.claim()?;
        let forward = Forward {
            host: machine.host.clone(),
            options: machine.options.clone(),
            control_path: paths.control.clone(),
            local_socket: paths.local.clone(),
            remote_socket: far_socket.clone(),
            reverse: None,
        };
        let tunnel = Tunnel::open_until(forward, self.trouble_report(shared), &self.stop)?;
        let remote = tunnel.remote().only_master();
        if let Some(managed) = &managed {
            poison::lock(&self.state, "machine link").far =
                Some((remote.clone(), managed.installed.clone()));
        }
        let mut ready = proto::MachineLinkInfo {
            local_socket: paths.local.clone(),
            control_socket: paths.control.clone(),
            remote_socket: far_socket,
            ..proto::MachineLinkInfo::default()
        };
        if let Some(managed) = &managed {
            ready.remote_home =
                proto::install::zeno_home(|name| managed.environment.get(name).cloned())
                    .map(|path| path.to_string_lossy().into_owned());
        }
        {
            let mut state = poison::lock(&self.state, "machine link");
            if self.stopped() {
                return Ok(());
            }
            if managed.is_none() {
                state.ready = Some(ready.clone());
            }
            state.traffic = Some(Arc::new(TrafficConnection::new(
                machine.host.clone(),
                machine.options.clone(),
                paths.traffic.clone(),
            )));
            state.tunnel = Some((tunnel, claim));
        }
        let start_if_needed = || {
            managed
                .as_ref()
                .is_some_and(|managed| self.start_if_needed(shared, &remote, managed, &ready))
        };
        // The first dial follows the start at once, so a sync the start made needs no other.
        let first_dial_synced = AtomicBool::new(start_if_needed());
        peer::hold_configured(
            shared,
            &machine.name,
            &paths.local,
            &|| self.stopped(),
            &self.stop,
            &|result| match result {
                Ok(()) => {
                    self.report_linked(shared);
                    let needs_ready = poison::lock(&self.state, "machine link").ready.is_none();
                    let synced = first_dial_synced.swap(false, Ordering::Relaxed);
                    if needs_ready {
                        start_if_needed();
                    } else if !synced && managed.is_some() {
                        // A daemon that kept running across the outage is not started again, and a
                        // change to the sync made meanwhile reached nobody.
                        self.resync_later(shared, Sync::All);
                    }
                }
                Err(detail) => {
                    // Whatever changed before the next dial succeeds has not been synced.
                    first_dial_synced.store(false, Ordering::Relaxed);
                    if let Some((tunnel, _)) = &poison::lock(&self.state, "machine link").tunnel {
                        tunnel.check_forward_after_failed_dial();
                    }
                    if remote.master_answers() {
                        self.report(shared, api::MachineLinkState::Unreachable, detail.to_string());
                        start_if_needed();
                    }
                }
            },
        );
        self.stop();
        Ok(())
    }

    /// Starts or adopts the far daemon, syncing the harness directories first so its first load
    /// has them. Says whether that sync succeeded. A sync already under way is left to finish,
    /// rather than waited for, since it may be stuck reading a mount.
    fn start_if_needed(
        &self,
        shared: &Shared,
        remote: &Remote,
        managed: &Managed,
        ready: &proto::MachineLinkInfo,
    ) -> bool {
        let _launching = poison::lock(&self.launching, "launching a linked daemon");
        if self.stopped() || self.suppress_start.load(Ordering::Acquire) || !remote.master_answers()
        {
            return false;
        }
        let synced = match self.syncing.try_lock() {
            Ok(_syncing) => {
                self.sync_directories(remote, &managed.installed, &shared.machine_links)
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let _syncing = poisoned.into_inner();
                self.sync_directories(remote, &managed.installed, &shared.machine_links)
            }
            Err(std::sync::TryLockError::WouldBlock) => false,
        };
        let assets = shared.machine_links.assets();
        match remote::ensure_running(
            remote,
            &managed.installed,
            &assets,
            Path::new(&ready.local_socket),
            &environment::for_far_daemon(&managed.environment),
        ) {
            Ok((reached, _)) => {
                let mut state = poison::lock(&self.state, "machine link");
                let info = state.ready.get_or_insert_with(|| ready.clone());
                if reached == Reached::Started {
                    info.started = true;
                }
            }
            Err(detail) => self.report(shared, api::MachineLinkState::Unreachable, detail),
        }
        synced
    }

    /// [`Worker::resync`] on a thread of its own, so that a harness directory on a mount that hangs
    /// holds up nothing but the sync.
    fn resync_later(self: &Arc<Self>, shared: &Arc<Shared>, scope: Sync) {
        let mut state = poison::lock(&self.state, "machine link");
        state.resync_requested = state.resync_requested.max(Some(scope));
        if state.resync_running {
            return;
        }
        state.resync_running = true;
        let running = Arc::clone(self);
        let serving = Arc::clone(shared);
        let started = std::thread::Builder::new()
            .name(format!("sync-{}", self.machine.name))
            .spawn(move || {
                loop {
                    let mut state = poison::lock(&running.state, "machine link");
                    let Some(scope) = state.resync_requested.take() else {
                        state.resync_running = false;
                        break;
                    };
                    drop(state);
                    running.resync(&serving, scope);
                }
            });
        if let Err(error) = started {
            state.resync_running = false;
            log::warn(
                "machine_links.harnesses_unsynced",
                fields! {
                    "machine" => self.machine.name.clone(),
                    "error" => error,
                    "impact" => "that machine keeps the harness directories it was last sent \
                                 until its link next connects",
                    "check" => "whether the daemon is out of threads",
                },
            );
        }
    }

    /// Syncs the harness directories to the managed machine this link reached, as the
    /// configuration says when the sync gets its turn: a sync queued behind another runs with the
    /// newest setting, so a later save is never undone by an earlier one finishing last.
    fn resync(&self, shared: &Shared, scope: Sync) {
        let _syncing = poison::lock(&self.syncing, "syncing harness directories");
        let far = poison::lock(&self.state, "machine link").far.clone();
        if let Some((remote, installed)) = far
            && !self.stopped()
        {
            match scope {
                Sync::Harnesses => {
                    if let Some(root) = shared.machine_links.harnesses() {
                        self.sync_harnesses(&remote, &installed, Some(&root));
                    }
                }
                Sync::All => {
                    self.sync_directories(&remote, &installed, &shared.machine_links);
                }
            }
        }
    }

    /// Makes the machine's synced harness directories, a person's and the installed packages',
    /// hold what this machine has, or removes them when there is nothing to sync. Its daemon
    /// reads the change within seconds, so nothing asks it to. A failure costs that machine those
    /// directories and nothing else, so it is logged and the link goes on. Says whether both
    /// succeeded.
    fn sync_directories(
        &self,
        remote: &Remote,
        installed: &remote::Installed,
        links: &MachineLinks,
    ) -> bool {
        let harnesses = self.sync_harnesses(remote, installed, links.harnesses().as_deref());
        let packages =
            directory_sync::sync_packages(remote, installed, links.packages().as_deref());
        let packages = self.logged(&PACKAGE_LOGS, packages);
        harnesses && packages
    }

    fn sync_harnesses(
        &self,
        remote: &Remote,
        installed: &remote::Installed,
        root: Option<&Path>,
    ) -> bool {
        self.logged(&HARNESS_LOGS, directory_sync::sync_harnesses(remote, installed, root))
    }

    fn logged(&self, logs: &SyncLogs, synced: Result<Synced, String>) -> bool {
        let machine = self.machine.name.clone();
        let warn_left_out = |left_out: &[directory_sync::LeftOut]| {
            for left in left_out {
                log::warn(
                    logs.left_out,
                    fields! {
                        "machine" => machine.clone(),
                        "directory" => left.directory.display(),
                        "problem" => left.problem.clone(),
                        "impact" => logs.left_out_impact,
                        "check" => "the problem named; the directory is sent at the next \
                                    connect or config save once it is put right",
                    },
                );
            }
        };
        let succeeded = synced.is_ok();
        match synced {
            Ok(Synced::Copied { directories, left_out }) => {
                warn_left_out(&left_out);
                log::info(
                    logs.synced,
                    fields! {
                        "machine" => machine,
                        "directories" => directories.join(","),
                        "left_out" => left_out.len(),
                    },
                );
            }
            Ok(Synced::Removed) => log::info(logs.removed, fields! { "machine" => machine }),
            Ok(Synced::Unchanged { left_out }) => warn_left_out(&left_out),
            Ok(Synced::Nothing) => {}
            Err(error) => log::warn(
                logs.unsynced,
                fields! {
                    "machine" => machine,
                    "error" => error,
                    "impact" => logs.unsynced_impact,
                    "check" => "the error, then reconnect or save the config file to sync again",
                },
            ),
        }
        succeeded
    }

    fn pause(&self, wait: Duration) {
        let slice = Duration::from_millis(100);
        let deadline = clock::machine_now() + wait;
        while !self.stopped() {
            let remaining = deadline.saturating_duration_since(clock::machine_now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(slice));
        }
    }
}

struct Managed {
    installed: remote::Installed,
    environment: BTreeMap<String, String>,
}

fn unavailable(detail: impl Into<String>) -> Failure {
    Failure { kind: FailureKind::Unreachable, detail: detail.into() }
}

struct Paths {
    local: String,
    control: String,
    /// What the second connection's control sockets begin with.
    traffic: String,
    lock: PathBuf,
}

impl Paths {
    fn for_link(socket: &Path, machine: &proto::SshMachine) -> io::Result<Paths> {
        let directory = transport_directory()?;
        let mut hash = Sha256::new();
        hash.update(socket.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(prost::Message::encode_to_vec(machine));
        let key = format!("{:x}", hash.finalize());
        let base = directory.join(&key[..24]);
        Ok(Paths {
            local: base.with_extension("sock").to_string_lossy().into_owned(),
            control: base.with_extension("ctl").to_string_lossy().into_owned(),
            traffic: base.with_extension("t").to_string_lossy().into_owned(),
            lock: base.with_extension("lock"),
        })
    }

    fn claim(&self) -> Result<File, Failure> {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.lock)
            .map_err(|error| unavailable(error.to_string()))?;
        // SAFETY: flock only borrows the open descriptor.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
            return Err(unavailable(format!(
                "waiting for the previous SSH link owner ({})",
                io::Error::last_os_error()
            )));
        }
        if Path::new(&self.control).exists() {
            let _ = zeno_ssh::end_master_at(&self.control);
        }
        Ok(lock)
    }
}

/// Unix sockets have to fit even when the daemon's state directory is deep under HOME.
fn transport_directory() -> io::Result<PathBuf> {
    // SAFETY: geteuid takes no arguments.
    let owner = unsafe { libc::geteuid() };
    let directory = PathBuf::from(format!("/tmp/zeno-ssh-{owner}"));
    match DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.uid() != owner || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory owned by this user", directory.display()),
        ));
    }
    Ok(directory)
}
