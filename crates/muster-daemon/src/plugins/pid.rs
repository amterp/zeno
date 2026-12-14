use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{IoFailure, PidExit, PidInfo, PidWatch, ProcessId, WatchingPid};

use super::exec::wait_pipes;
use super::{ToWorker, WorkerSender};
use crate::clock;

mod os;

const PROC_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const MAX_PID_WATCHES: usize = 256;

pub(super) struct PidWatches {
    state: Arc<Mutex<State>>,
    wake: UnixStream,
    thread: Option<JoinHandle<()>>,
    sender: WorkerSender,
}

#[derive(Default)]
struct State {
    watches: BTreeMap<ProcessId, Watch>,
    stopping: bool,
}

#[derive(Clone)]
struct Watch {
    pid: i32,
    start_time_ns: u64,
    descriptor: Option<Arc<OwnedFd>>,
}

impl PidWatches {
    pub(super) fn new(sender: &WorkerSender) -> io::Result<Self> {
        let state: Arc<Mutex<State>> = Arc::default();
        let (wake, mut ready) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        ready.set_nonblocking(true)?;
        let thread_state = Arc::clone(&state);
        let report = sender.clone();
        let thread = thread::Builder::new().name("plugin-pid-watch".into()).spawn(move || {
            if let Err(error) = watch_all(&thread_state, &mut ready, &report) {
                log::warn(
                    "plugin.pid_watch.failed",
                    fields! {
                        "error" => error,
                        "impact" => "pending PID watches could not report their process exit",
                    },
                );
                let watches = {
                    let mut state = poison::lock(&thread_state, "plugin.pid_watch");
                    state.stopping = true;
                    std::mem::take(&mut state.watches)
                };
                for (id, watch) in watches {
                    report_exit(&report, id, watch.pid, Some("error"));
                }
            }
        })?;
        Ok(Self { state, wake, thread: Some(thread), sender: sender.clone() })
    }

    pub(super) fn watch(&self, id: ProcessId, request: PidWatch) -> Result<PidInfo, IoFailure> {
        let before = WatchingPid::observed(request, os::start_time_ns(request.pid)?);
        if before.immediate_exit.is_some() {
            return Ok(self.immediate(id, before));
        }
        if poison::lock(&self.state, "plugin.pid_watch").watches.len() >= MAX_PID_WATCHES {
            return Err(IoFailure::new("watch_limit"));
        }
        let start_time_ns = before.info.start_time_ns.expect("a live PID has a start time");
        let descriptor = match os::register(request.pid) {
            Ok(descriptor) => descriptor,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                return Ok(self.immediate(id, WatchingPid::observed(request, None)));
            }
            Err(error) => return Err(error.into()),
        };
        let after = WatchingPid::observed(
            PidWatch { expected_start_time_ns: Some(start_time_ns), ..request },
            os::start_time_ns(request.pid)?,
        );
        if after.immediate_exit.is_some() {
            return Ok(self.immediate(id, after));
        }
        let mut state = poison::lock(&self.state, "plugin.pid_watch");
        if state.stopping {
            return Err(IoFailure::new("watch_unavailable"));
        }
        state.watches.insert(
            id,
            Watch { pid: request.pid, start_time_ns, descriptor: descriptor.map(Arc::new) },
        );
        self.wake();
        Ok(after.info)
    }

    fn immediate(&self, id: ProcessId, observed: WatchingPid) -> PidInfo {
        if let Some(exit) = observed.immediate_exit {
            let _ = self.sender.send(ToWorker::PidExited(id, exit));
        }
        observed.info
    }

    pub(super) fn stop(&self, id: ProcessId) {
        if poison::lock(&self.state, "plugin.pid_watch").watches.remove(&id).is_some() {
            self.wake();
        }
    }

    fn wake(&self) {
        let _ = (&self.wake).write(&[1]);
    }
}

impl Drop for PidWatches {
    fn drop(&mut self) {
        poison::lock(&self.state, "plugin.pid_watch").stopping = true;
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch_all(
    state: &Mutex<State>,
    ready: &mut UnixStream,
    report: &WorkerSender,
) -> io::Result<()> {
    let readable = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let mut next_check = clock::machine_now();
    loop {
        let watches: Vec<_> = {
            let state = poison::lock(state, "plugin.pid_watch");
            if state.stopping {
                return Ok(());
            }
            state.watches.iter().map(|(id, watch)| (*id, watch.clone())).collect()
        };
        // The snapshot keeps each descriptor open until poll returns, even after cancellation.
        let mut fallback = false;
        let mut poll = Vec::with_capacity(watches.len() + 1);
        poll.push(readable(ready.as_raw_fd()));
        for (_, watch) in &watches {
            let fd = watch.descriptor.as_ref().map_or(-1, AsRawFd::as_raw_fd);
            fallback |= fd == -1;
            poll.push(readable(fd));
        }
        let wait = fallback.then(|| next_check.saturating_duration_since(clock::machine_now()));
        wait_pipes(&mut poll, wait)?;
        if poll[0].revents != 0 {
            let mut bytes = [0; 256];
            if !drain(ready, &mut bytes)? {
                return Ok(());
            }
        }
        let now = clock::machine_now();
        let check = fallback && now >= next_check;
        if check {
            next_check = now + PROC_CHECK_INTERVAL;
        }
        report_exits(state, report, watches, &poll[1..], check);
    }
}

fn drain(ready: &mut UnixStream, bytes: &mut [u8]) -> io::Result<bool> {
    loop {
        match ready.read(bytes) {
            Ok(0) => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
            Err(error) => return Err(error),
        }
    }
}

fn report_exits(
    state: &Mutex<State>,
    report: &WorkerSender,
    watches: Vec<(ProcessId, Watch)>,
    poll: &[libc::pollfd],
    check: bool,
) {
    for ((id, watch), polled) in watches.into_iter().zip(poll) {
        let reason = if polled.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            None
        } else if polled.revents != 0 {
            Some("error")
        } else if check && watch.descriptor.is_none() {
            match os::start_time_ns(watch.pid) {
                Ok(Some(start_time_ns)) if start_time_ns == watch.start_time_ns => continue,
                Ok(_) => None,
                Err(_) => Some("error"),
            }
        } else {
            continue;
        };
        if poison::lock(state, "plugin.pid_watch").watches.remove(&id).is_some() {
            report_exit(report, id, watch.pid, reason);
        }
    }
}

fn report_exit(report: &WorkerSender, id: ProcessId, pid: i32, reason: Option<&'static str>) {
    let _ = report.send(ToWorker::PidExited(id, PidExit { pid, already_gone: false, reason }));
}
