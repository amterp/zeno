//! A clock the daemon's test holds, in a debug build.
//!
//! The test harness listens on a socket and names it in [`SOCKET`]. A daemon given that dials it
//! before it starts anything, so that no thread ever reads the running clock, and is told the
//! time: `held <milliseconds since the Unix epoch>`. One that cannot dial stops, since a test of a
//! held clock says nothing about a running one. A restarted daemon, or the one a handoff starts,
//! dials in its turn and goes on at the test's time.
//!
//! From then on the test moves the clock: `advance <milliseconds>`, answered `settled <number>`
//! once the daemon has done all that led to, with the number of the last line in its log then.
//! A daemon that does not serve yet answers `moved`, and one that does not settle in time
//! `unsettled <what had not finished>`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use crate::clock::{self, Held};
use crate::daemon_log;
use crate::pane::PaneIo;
use crate::session::Shared;
use crate::settle::{COUNTS, Came, Station, settle};

/// The socket a test moves this daemon's clock over.
pub(crate) const SOCKET: &str = "MUSTER_DAEMON_TEST_CLOCK";

/// How long an advance may take before the test is told what has not finished.
const PATIENCE: Duration = Duration::from_secs(15);

static SERVING: OnceLock<Weak<Shared>> = OnceLock::new();

/// Holds the clock if a test asked for it to be.
pub(crate) fn hold_if_asked() -> Result<(), String> {
    let Some(socket) = std::env::var_os(SOCKET) else { return Ok(()) };
    let dial = || -> Result<(), String> {
        let mut stream = UnixStream::connect(&socket).map_err(|error| error.to_string())?;
        let mut lines = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
        let mut line = String::new();
        lines.read_line(&mut line).map_err(|error| error.to_string())?;
        let now_ms = line
            .strip_prefix("held ")
            .and_then(|ms| ms.trim().parse().ok())
            .ok_or_else(|| format!("the test said {line:?}"))?;
        let held = clock::hold(now_ms);
        std::thread::Builder::new()
            .name("test clock".to_string())
            .spawn(move || {
                for line in lines.lines().map_while(Result::ok) {
                    if writeln!(stream, "{}", answer(held, &line)).is_err() {
                        return;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    };
    dial().map_err(|why| {
        format!("could not be told the time by its test at {}: {why}", socket.to_string_lossy())
    })
}

/// The daemon is about to accept connections, with every loop started.
pub(crate) fn serves(shared: &Arc<Shared>) {
    let _ = SERVING.set(Arc::downgrade(shared));
}

fn answer(held: &Held, line: &str) -> String {
    let Some(by_ms) = line.strip_prefix("advance ").and_then(|ms| ms.parse().ok()) else {
        return format!("unsettled a test clock that was asked {line:?}");
    };
    let Some(shared) = SERVING.get().and_then(Weak::upgrade) else {
        held.advance(by_ms);
        return "moved".to_string();
    };
    match advance(&shared, held, by_ms) {
        Ok(()) => format!("settled {}", daemon_log::last_number()),
        Err(unfinished) => format!("unsettled {unfinished}"),
    }
}

/// Settles at the time it is, so that every wait that has begun is measured from now, and again
/// at the time it becomes.
fn advance(shared: &Arc<Shared>, held: &Held, by_ms: u64) -> Result<(), String> {
    let deadline = clock::machine_now() + PATIENCE;
    while shared.lock().restoring() {
        if clock::machine_now() >= deadline {
            return Err("bringing the saved panes back".to_string());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let stations = stations(shared);
    settle(&COUNTS, &stations, deadline)?;
    held.advance(by_ms);
    shared.lock().core_actions.expire(clock::now());
    settle(&COUNTS, &stations, deadline)
}

/// The daemon's loops, in the order work flows between them.
fn stations(shared: &Arc<Shared>) -> Vec<Station<'_>> {
    fn at<'a>(name: &'static str, visit: impl Fn(bool) -> Came<'a> + 'a) -> Station<'a> {
        Station { name, visit: Box::new(visit) }
    }
    let panes = || -> Vec<Arc<PaneIo>> {
        let terminals = shared
            .lock()
            .each_pane(|pane| pane.body.terminal().map(|terminal| Arc::clone(&terminal.io)));
        terminals.into_iter().flatten().collect()
    };
    vec![
        at("a pane's reader", move |look| {
            let asked: Vec<_> = panes().into_iter().map(|io| (io.visit_reader(look), io)).collect();
            Box::new(move || asked.iter().all(|(asked, io)| io.reader_came_round(*asked)))
        }),
        at("the publisher", |_| {
            let reports = shared.lock().reports();
            Box::new(move || reports.settle(Duration::from_millis(50)))
        }),
        at("the doorbell", |_| shared.doorbell.visit()),
        at("the plugins", |_| shared.plugins.visit()),
        at("the verbs", |_| shared.plugins.verbs().visit()),
        at("the schedules", |_| shared.schedules.visit()),
        at("a pane's writer", move |_| {
            let panes = panes();
            Box::new(move || panes.iter().all(|io| io.has_written()))
        }),
        at("the saver", |_| {
            let saver = shared.lock().persister();
            saver.visit()
        }),
    ]
}
