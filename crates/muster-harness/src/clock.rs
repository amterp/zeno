//! A daemon whose clock the test holds.
//!
//! The daemon times what it waits on an agent, a person or a policy for by a clock of its own
//! (`muster-daemon`'s `clock.rs`). A test of such a wait starts its daemon with
//! [`Daemon::start_held`] and moves that clock with [`Daemon::advance`], rather than waiting as
//! long as the daemon does. `docs/testing.md` says what such a test has to mind.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::agents::Layout;
use crate::daemon::{Daemon, tail};

/// The daemon's variable naming the socket it is told the time over (`muster-daemon`'s
/// `test_clock.rs`).
pub(crate) const TEST_CLOCK: &str = "MUSTER_DAEMON_TEST_CLOCK";

/// How long an answer to an advance may take: longer than the daemon gives itself, so that it is
/// the daemon that says what it was waiting for.
const ANSWER: Duration = Duration::from_secs(20);

/// The clock of one [`Daemon`], which every process serving it in turn runs on.
#[derive(Debug)]
pub(crate) struct Clock {
    socket: PathBuf,
    held: Arc<Held>,
    accepting: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Held {
    /// One lock for both, so that a daemon dialing while the clock is moved is told the time
    /// before or after, and is moved along only if it was before.
    time: Mutex<Time>,
    over: AtomicBool,
}

#[derive(Debug)]
struct Time {
    now_ms: u64,
    daemons: Vec<BufReader<UnixStream>>,
}

impl Held {
    fn time(&self) -> MutexGuard<'_, Time> {
        self.time.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clock {
    /// A clock held at the time it is, for a daemon whose scratch directory is `root`.
    pub(crate) fn start(root: &Path) -> Clock {
        let socket = root.join("clock.sock");
        let listener = UnixListener::bind(&socket)
            .unwrap_or_else(|error| panic!("could not listen on {}: {error}", socket.display()));
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("the machine knows the date");
        let now_ms = u64::try_from(now.as_millis()).expect("a date in this era");
        let held = Arc::new(Held {
            time: Mutex::new(Time { now_ms, daemons: Vec::new() }),
            over: AtomicBool::new(false),
        });
        let telling = Arc::clone(&held);
        let accepting = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if telling.over.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                let mut time = telling.time();
                if stream.set_read_timeout(Some(ANSWER)).is_ok()
                    && writeln!(stream, "held {}", time.now_ms).is_ok()
                {
                    time.daemons.push(BufReader::new(stream));
                }
            }
        });
        Clock { socket, held, accepting: Some(accepting) }
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    /// Moves the clock on by `by`, and returns the number of the last line in the daemon's log
    /// once it has done all that led to. The error is what it had not finished.
    fn advance(&self, by: Duration) -> Result<u64, String> {
        let by_ms = u64::try_from(by.as_millis()).expect("an advance fits in milliseconds");
        assert_eq!(by, Duration::from_millis(by_ms), "the clock moves in whole milliseconds");
        let mut time = self.held.time();
        time.now_ms += by_ms;
        // A daemon that has exited is found out here, or by its answer below.
        time.daemons.retain_mut(|daemon| writeln!(daemon.get_mut(), "advance {by_ms}").is_ok());
        // The newest daemon's answer counts. The one it took over from may still be ending, and
        // numbers the lines of its log separately.
        let mut answered = Err("starting, or had exited".to_string());
        time.daemons.retain_mut(|daemon| {
            let mut answer = String::new();
            match daemon.read_line(&mut answer) {
                Ok(0) => return false,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => return false,
                Err(error) => {
                    answered = Err(format!("answering at all ({error})"));
                    return true;
                }
            }
            match answer.trim().split_once(' ').unwrap_or((answer.trim(), "")) {
                ("settled", number) => {
                    answered = Ok(number.parse().expect("a settled daemon numbers its log"));
                }
                // One taking over, which another still serves for.
                ("moved", _) => {}
                (_, what) => answered = Err(what.to_string()),
            }
            true
        });
        answered
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.held.over.store(true, Ordering::SeqCst);
        // Wakes the thread that accepts, for it to see that the clock is done with.
        if UnixStream::connect(&self.socket).is_ok()
            && let Some(accepting) = self.accepting.take()
        {
            let _ = accepting.join();
        }
    }
}

impl Daemon {
    /// [`Daemon::start_detecting`], with the daemon's clock held still until [`Daemon::advance`]
    /// moves it.
    pub fn start_held() -> Daemon {
        Daemon::start_held_with(&[])
    }

    /// [`Daemon::start_held`], with more in the daemon's environment.
    pub fn start_held_with(environment: &[(&str, &str)]) -> Daemon {
        Daemon::start_detecting_with(&held(environment))
    }

    /// [`Daemon::start_held`], with the fake agent under the id `agent`, laid out as
    /// [`Daemon::start_detecting_laid_out`] lays it out.
    pub fn start_held_laid_out(agent: &str, layout: Layout) -> Daemon {
        Daemon::start_detecting_laid_out(agent, layout, &held(&[]))
    }

    /// [`Daemon::start_held`], with `plugins` as its built-in Lua plugins, as
    /// [`Daemon::start_with_plugins`] takes them.
    pub fn start_held_with_plugins(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
    ) -> Daemon {
        Daemon::start_detecting_with_plugins_and_environment(binary, plugins, &held(&[]))
    }

    pub(crate) fn is_held(&self) -> bool {
        self.clock().is_some()
    }

    /// Moves the daemon's clock on by `by`, and waits until the daemon has done all it does by
    /// then. Returns the number of the last line in its log, through which a test that says
    /// something did not happen reads it ([`crate::Control::count_logged`]).
    ///
    /// Nothing outside the daemon is waited for: not what an agent paints, nor another machine.
    pub fn advance(&self, by: Duration) -> u64 {
        let clock = self.clock().expect("advance needs a daemon from Daemon::start_held");
        clock.advance(by).unwrap_or_else(|what| {
            panic!(
                "the daemon did not settle after its clock moved on {by:?}: it had not finished \
                 {what}.\n  Impact: whatever this test asserts next could be read too early.\n  \
                 Check: crates/muster-daemon/src/settle.rs, for what it waits for and why; a \
                 loop that waits on something outside the daemon has to be marked away.\n  Its \
                 log ended:\n{}",
                tail(&self.root().join("daemon.log"))
            )
        })
    }

    /// [`Daemon::advance`] with the clock left where it is: waits until the daemon has done all it
    /// does now.
    pub fn settle(&self) -> u64 {
        self.advance(Duration::ZERO)
    }
}

/// `environment`, with the daemon's clock held.
fn held<'a>(environment: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut environment = environment.to_vec();
    // Replaced by the socket's path once the daemon has a directory to put it in.
    environment.push((TEST_CLOCK, ""));
    environment
}
