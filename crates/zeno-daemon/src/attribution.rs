//! Which agent sent a report (MIP-3, section 8; Fencil: daemon-agent-detection-and-reports).
//!
//! A report names its pane through `$ZENO_PANE`, which every process started in the pane
//! inherits: a `claude -p` the agent runs from its Bash tool, or an agent in a tmux server
//! started there. Their hooks would report into the outer agent's pane. The connection says who
//! sent the report, so the daemon walks up from the sender to the nearest process detection
//! would call an agent, and the session compares that process's group with the group the pane's
//! own agent was found in.
//!
//! Only a positive answer refuses. A sender this daemon cannot see, a lookup that fails, a walk
//! that reaches no agent - a report backgrounded until its hook exited, which leaves it to
//! launchd - or a pane with no identified agent all accept, as every report was accepted before.
//! Process groups rather than pids, because a harness started through a wrapper is several
//! processes that all read as the agent, and its hooks hang off any of them; they share the
//! group unless one leaves it, which a Bash tool's shell does. A harness's helper - its own
//! binary run under a name its manifest lists, as Codex runs its Linux sandbox - is not an agent,
//! so a walk goes past it to the agent that started it.
//!
//! A harness's server is where a walk stops instead, and the report is refused whatever pane it
//! names. Codex's shared app-server runs the commands and hooks of every Codex session on the
//! machine, all with the environment of whichever session started it, and stays its child while
//! that session runs: walking past it would find that session's agent and file every other
//! session's reports under its pane (`docs/observations/codex-0.160.0.md`, section 1).
//!
//! A `zeno msg` request names its pane the same way, and is walked too when it names one. A
//! server refuses it. A nested agent the pane's agent started speaks for that agent, so its posts
//! are the pane's, where its reports would overwrite the pane's own agent's state; but it does not
//! read for that agent, so its reads and waits are refused, since its messaging hooks would take
//! the pane's messages and wakes. Nor does it give the pane its own addresses: what it is taken
//! for carries the pane alone, and one naming another participant, or sent once its own wake socket is
//! a participant's, is a session of its own.
//!
//! No walk finds an agent until the detection manifests load, which a starting daemon does in the
//! background. A report waits for them and is then taken, as one from a sender it cannot see is.
//! A request waits and is then refused: taken, an agent's would be the person's.

use std::collections::HashSet;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_detect::{Manifests, Processes, System, identify_process, server_of};

use crate::ends_with;

/// How far up a walk goes before it gives up and accepts. A hook sits two or three processes
/// below its agent.
const DEPTH: usize = 32;

/// How many offending processes are remembered as already logged, before the memory starts over.
const LOGGED: usize = 256;

/// What a walk is asked about: a report, or a `zeno msg` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Asked {
    Report,
    Request,
}

impl Asked {
    fn noun(self) -> &'static str {
        match self {
            Asked::Report => "report",
            Asked::Request => "request",
        }
    }
}

/// Who sent a report, as far as a walk up from its sender can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sender {
    Agent(Nearest),
    Server(Server),
}

/// The nearest process above a report's sender that detection would call an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Nearest {
    pub(crate) pid: u32,
    pub(crate) group: u32,
    pub(crate) agent: String,
}

/// A harness's binary above a report's sender, serving sessions other than its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    pub(crate) pid: u32,
    pub(crate) agent: String,
    pub(crate) subcommand: String,
    pub(crate) remedy: String,
}

impl Server {
    /// Why what was `asked` through this server is refused, and what a person does about it.
    pub(crate) fn refusal(&self, asked: Asked) -> String {
        format!(
            "this {} came through `{} {}` (pid {}), which runs the commands and hooks of every \
             {} session on this machine with the environment of the session that started it, so \
             it cannot say which pane it is from. To fix it, {}",
            asked.noun(),
            self.agent,
            self.subcommand,
            self.pid,
            self.agent,
            self.remedy
        )
    }
}

/// Whether the socket was opened by the native window from this daemon's install.
#[cfg(target_os = "macos")]
pub(crate) fn peer_is_native_window(stream: &UnixStream) -> bool {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // libproc uses the PID and its version in the audit token together, so a recycled PID
    // or a process that exec'd after connecting cannot authenticate as the new executable.
    unsafe extern "C" {
        fn proc_pidpath_audittoken(
            token: *mut [libc::c_uint; 8],
            buffer: *mut libc::c_void,
            size_bytes: u32,
        ) -> libc::c_int;
    }

    let daemon = zeno_daemon_client::responsibility::daemon_executable();
    let Ok(daemon) = daemon.and_then(|path| path.canonicalize()) else {
        return false;
    };
    let Some(directory) = daemon.parent() else { return false };
    let bundled = Path::new("Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon");
    let window = if daemon.ends_with(bundled) {
        directory.ancestors().nth(4).map(|contents| contents.join("MacOS/zeno"))
    } else {
        let swift_pm = directory
            .parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .is_some_and(|target| target.ends_with("-apple-macosx"));
        swift_pm.then(|| directory.join("zeno"))
    };
    let Some(window) = window else { return false };

    let mut token = [0; 8];
    let Ok(token_bytes) = libc::socklen_t::try_from(size_of_val(&token)) else { return false };
    let mut size_bytes = token_bytes;
    // SAFETY: the token and length are writable and the socket remains open while borrowed.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            (&raw mut token).cast(),
            &raw mut size_bytes,
        )
    };
    if read != 0 || size_bytes != token_bytes {
        return false;
    }
    let mut path = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let Ok(path_bytes) = u32::try_from(path.len()) else { return false };
    // SAFETY: the token has the audit_token_t layout, and the path is writable for its length.
    let read =
        unsafe { proc_pidpath_audittoken(&raw mut token, path.as_mut_ptr().cast(), path_bytes) };
    read > 0
        && CStr::from_bytes_until_nul(&path)
            .is_ok_and(|path| Path::new(OsStr::from_bytes(path.to_bytes())) == window)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn peer_is_native_window(_: &UnixStream) -> bool {
    false
}

/// The process on the other end of a connection, when the OS will say.
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "macos")]
    {
        let mut pid: libc::pid_t = 0;
        let mut size = libc::socklen_t::try_from(size_of::<libc::pid_t>()).ok()?;
        // SAFETY: `pid` is valid for `size` bytes of writes, which is what LOCAL_PEERPID writes.
        let read = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &raw mut size,
            )
        };
        (read == 0).then_some(pid).and_then(|pid| u32::try_from(pid).ok()).filter(|&p| p > 0)
    }
    #[cfg(target_os = "linux")]
    {
        u32::try_from(peer_credentials(fd)?.pid).ok().filter(|&pid| pid > 0)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = fd;
        None
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let mut uid = 0;
    let mut gid = 0;
    // SAFETY: both output pointers and the socket are valid during the call.
    let read = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
    (read == 0).then_some(uid)
}

#[cfg(target_os = "linux")]
pub(crate) fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    Some(peer_credentials(stream.as_raw_fd())?.uid)
}

#[cfg(target_os = "linux")]
fn peer_credentials(fd: std::os::fd::RawFd) -> Option<libc::ucred> {
    let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = libc::socklen_t::try_from(size_of::<libc::ucred>()).ok()?;
    // SAFETY: credentials has room for the size bytes SO_PEERCRED writes.
    let read = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut size,
        )
    };
    (read == 0).then_some(credentials)
}

/// The nearest agent or server at or above `sender` on this machine, if a walk finds one.
pub(crate) fn sender(sender: u32, manifests: &Manifests) -> Option<Sender> {
    sender_with(sender, &ends(), &System, manifests)
}

/// Every process from `sender` up to (but excluding) pid 1 or where a walk [`ends`].
/// Used to tell whether a caller is running inside one of this daemon's panes before accepting a
/// delegated attachment token.
pub(crate) fn ancestors(sender: u32) -> Vec<u32> {
    ancestors_with(sender, &ends(), &System)
}

pub(crate) fn ancestors_with(
    sender: u32,
    ends: &HashSet<u32>,
    processes: &impl Processes,
) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut pid = sender;
    for _ in 0..DEPTH {
        if pid <= 1 || ends.contains(&pid) {
            break;
        }
        chain.push(pid);
        let Some(placed) = processes.placed(pid) else { break };
        pid = placed.parent;
    }
    chain
}

/// The walk itself, over any process source. Stops without an answer at pid 1, at a process in
/// `ends`, at a process it cannot read, and after [`DEPTH`] steps.
pub(crate) fn sender_with(
    sender: u32,
    ends: &HashSet<u32>,
    processes: &impl Processes,
    manifests: &Manifests,
) -> Option<Sender> {
    let mut pid = sender;
    for _ in 0..DEPTH {
        if pid <= 1 || ends.contains(&pid) {
            return None;
        }
        let placed = processes.placed(pid)?;
        if let Some((agent, server)) = server_of(&placed.process, manifests) {
            return Some(Sender::Server(Server {
                pid,
                agent: agent.id().to_string(),
                subcommand: server.subcommand,
                remedy: server.remedy,
            }));
        }
        if let Some(agent) = identify_process(&placed.process, manifests) {
            let agent = agent.id().to_string();
            return Some(Sender::Agent(Nearest { pid, group: placed.group, agent }));
        }
        pid = placed.parent;
    }
    None
}

/// Where a walk ends with nothing found: at this daemon, which everything in a pane is below, and
/// at the test a test's daemon stops with, since an agent may be running the test. Not at what is
/// above this daemon, which at first includes the agent whose command started it.
fn ends() -> HashSet<u32> {
    std::iter::once(std::process::id()).chain(ends_with::owner()).collect()
}

/// Whether a refusal of what was `asked` from `pid` is yet to be logged: an agent's hooks report
/// on every turn, and one line per process and kind says all there is to say.
fn first_refusal(pid: u32, asked: Asked) -> bool {
    static LOGGED_PIDS: Mutex<Option<HashSet<(u32, Asked)>>> = Mutex::new(None);
    let mut logged = poison::lock(&LOGGED_PIDS, "daemon.report.refused");
    let logged = logged.get_or_insert_with(HashSet::new);
    if logged.len() >= LOGGED {
        logged.clear();
    }
    logged.insert((pid, asked))
}

/// Logs that the manifests had not loaded after `waited`, so what was `asked` could not be
/// attributed: a report is taken, and a request refused. Once per daemon for each of the two.
pub(crate) fn unattributed(sender: Option<u32>, waited: Duration, asked: Asked) {
    static REPORTS: AtomicBool = AtomicBool::new(false);
    static REQUESTS: AtomicBool = AtomicBool::new(false);
    let (logged, event, impact) = match asked {
        Asked::Report => (
            &REPORTS,
            "daemon.report.unattributed",
            "until they load, every report is taken as one from the pane's own agent would be, so \
             a nested agent's or a shared server's reports can land in the pane they name; this \
             is logged once per daemon",
        ),
        Asked::Request => (
            &REQUESTS,
            "msg.request.unattributed",
            "until they load, every msg request but `who`, `log` and `groups` is refused, the \
             person's included, since an agent's would be taken as the person's; `zeno msg` \
             asks again for a while; this is logged once per daemon",
        ),
    };
    if logged.swap(true, Ordering::Relaxed) {
        return;
    }
    log::warn(
        event,
        fields! {
            "sender_pid" => sender.map_or_else(|| "unknown".to_string(), |pid| pid.to_string()),
            "waited_ms" => waited.as_millis(),
            "why" => format!(
                "the agent detection manifests had not loaded, so which agent sent the {} could \
                 not be told",
                asked.noun()
            ),
            "impact" => impact,
            "check" => "the daemon.detect.loaded line after this one, whose ms says how long the \
                        load took; one that never comes is a load reading an override directory \
                        (~/.zeno/agent-detection) on a mount that hangs",
        },
    );
}

/// Logs a report refused because `nearest` sent it, once per process.
pub(crate) fn refused(pane: &str, own: &str, nearest: &Nearest) {
    if !first_refusal(nearest.pid, Asked::Report) {
        return;
    }
    log::warn(
        "daemon.report.foreign_agent",
        fields! {
            "pane" => pane,
            "agent" => own,
            "sender_agent" => nearest.agent,
            "sender_pid" => nearest.pid,
            "why" => "the report came from an agent process outside the process group the \
                      pane's own agent runs in, which a pane's environment passed on to it",
            "impact" => "its reports are refused while it runs, so the pane shows its own agent's \
                         state and facts rather than the nested one's; this is logged once per \
                         process",
            "check" => "what the pane's agent started: a `claude -p`, `codex exec` or \
                        `opencode run` from its shell, or a tmux server started in the pane",
        },
    );
}

/// Logs a report refused because it came through `server`, once per server.
pub(crate) fn refused_through_server(pane: &str, server: &Server) {
    if !first_refusal(server.pid, Asked::Report) {
        return;
    }
    log::warn(
        "daemon.report.shared_server",
        fields! {
            "pane" => pane,
            "sender_agent" => server.agent,
            "server" => format!("{} {}", server.agent, server.subcommand),
            "server_pid" => server.pid,
            "why" => "the report came from below a server that runs the work of every session of \
                      its harness on this machine, with the environment of whichever session \
                      started it, so the pane it names may not be the one it came from",
            "impact" => "every report through this server is refused, so its sessions' panes are \
                         read off their screens, and an agent's own `report --waiting` fails; \
                         this is logged once per server",
            "check" => server.remedy,
        },
    );
}

/// Logs a `zeno msg` read or wait refused because `nearest`, an agent nested in the pane, sent
/// it, once per process.
pub(crate) fn request_from_nested(pane: &str, own: &str, nearest: &Nearest) {
    if !first_refusal(nearest.pid, Asked::Request) {
        return;
    }
    log::warn(
        "msg.request.nested_agent",
        fields! {
            "pane" => pane,
            "agent" => own,
            "sender_agent" => nearest.agent,
            "sender_pid" => nearest.pid,
            "why" => "a msg read or wait came from an agent process outside the process group \
                      the pane's own agent runs in, which a pane's environment passed on to it",
            "impact" => "its reads and waits are refused while it runs, so the pane's own agent \
                         keeps its messages unread and its wakes; its posts are still the pane's; \
                         this is logged once per process",
            "check" => "what the pane's agent started: a `claude -p`, `codex exec` or \
                        `opencode run` from its shell whose messaging hooks run `zeno msg`",
        },
    );
}

/// Logs a `zeno msg` request refused because it came through `server`, once per server.
pub(crate) fn request_through_server(pane: &str, server: &Server) {
    if !first_refusal(server.pid, Asked::Request) {
        return;
    }
    log::warn(
        "msg.request.shared_server",
        fields! {
            "pane" => pane,
            "sender_agent" => server.agent,
            "server" => format!("{} {}", server.agent, server.subcommand),
            "server_pid" => server.pid,
            "why" => "the request came from below a server that runs the work of every session of \
                      its harness on this machine, with the environment of whichever session \
                      started it, so the pane it names may not be the one it came from",
            "impact" => "every msg request through this server is refused, so its sessions neither \
                         post nor read, and their messaging hooks deliver nothing; this is logged \
                         once per server",
            "check" => server.remedy,
        },
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zeno_detect::{Job, Placed, Process};

    use super::*;

    /// A process table: pid to (name, argv, parent, group).
    struct Table(HashMap<u32, (&'static str, Vec<&'static str>, u32, u32)>);

    impl Processes for Table {
        fn leader(&self, _: u32) -> Option<Job> {
            None
        }
        fn job(&self, _: u32, _: u32) -> Option<Job> {
            None
        }
        fn agent_hint(&self, _: u32) -> Option<String> {
            None
        }
        fn placed(&self, pid: u32) -> Option<Placed> {
            let (name, argv, parent, group) = self.0.get(&pid)?.clone();
            Some(Placed {
                process: Process {
                    pid,
                    parent: Some(parent),
                    name: name.to_string(),
                    argv0: None,
                    argv: Some(argv.into_iter().map(str::to_string).collect()),
                },
                parent,
                group,
            })
        }
    }

    /// What a daemon built from this checkout detects with: Claude Code's manifest is one of
    /// the harness directories Zeno ships rather than compiled in.
    fn manifests() -> Manifests {
        let shipped =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        Manifests::shipped(&shipped).0
    }

    /// The walk's answer, which these cases expect to be an agent when there is one.
    fn nearest(
        sender: u32,
        ends: &HashSet<u32>,
        processes: &impl Processes,
        manifests: &Manifests,
    ) -> Option<Nearest> {
        match sender_with(sender, ends, processes, manifests)? {
            Sender::Agent(nearest) => Some(nearest),
            Sender::Server(server) => panic!("the walk stopped at a server: {server:?}"),
        }
    }

    /// The pane's shell 10 runs `claude` 20 in group 20, whose hook shell 30 runs the report 40;
    /// its Bash tool's shell 50 leaves the group, and runs a `claude -p` 60 whose hook shell 70
    /// runs a report 80. The daemon is 2.
    fn table() -> Table {
        Table(HashMap::from([
            (10, ("zsh", vec!["-zsh"], 2, 10)),
            (20, ("claude", vec!["claude"], 10, 20)),
            (30, ("sh", vec!["/bin/sh", "-c", "\"$ZENO_DAEMON\" report"], 20, 20)),
            (40, ("zeno-daemon", vec!["zeno-daemon", "report"], 30, 20)),
            (50, ("zsh", vec!["/bin/zsh", "-c", "claude -p hi"], 20, 50)),
            (60, ("claude", vec!["claude", "-p", "hi"], 50, 50)),
            (70, ("sh", vec!["/bin/sh", "-c", "\"$ZENO_DAEMON\" report"], 60, 50)),
            (80, ("zeno-daemon", vec!["zeno-daemon", "report"], 70, 50)),
            (90, ("zeno-daemon", vec!["zeno-daemon", "report"], 1, 90)),
        ]))
    }

    #[test]
    fn a_hook_is_its_own_agents_and_a_nested_agents_hook_is_the_nested_agents() {
        let daemon = HashSet::from([2]);
        let own = nearest(40, &daemon, &table(), &manifests()).unwrap();
        assert_eq!((own.pid, own.group, own.agent.as_str()), (20, 20, "claude"));
        let nested = nearest(80, &daemon, &table(), &manifests()).unwrap();
        assert_eq!((nested.pid, nested.group), (60, 50), "past the hook's shell to the nested one");
    }

    /// Codex on Linux, as measured on a devenv: the pane's shell 100 runs `codex` 110 in group
    /// 110, which runs each command under its sandbox helper 120, its own binary under another
    /// argv[0], in a group of its own. The model's own report 140 is the pane's codex's. A
    /// `codex exec` 150 started through that helper is a nested agent, and so is one 180 that a
    /// shell given only that command exec'd into, a child of the pane's codex in a group of its
    /// own: which agent sits directly above is no test, and the helper's name is.
    #[test]
    fn a_codex_helper_is_walked_past_and_a_nested_codex_exec_is_not() {
        let table = Table(HashMap::from([
            (100, ("zsh", vec!["-zsh"], 2, 100)),
            (110, ("codex", vec!["codex"], 100, 110)),
            (120, ("codex", vec!["codex-linux-sandbox", "--sandbox-policy", "{}"], 110, 120)),
            (130, ("bash", vec!["/bin/bash", "-lc", "\"$ZENO_DAEMON\" report"], 120, 120)),
            (140, ("zeno-daemon", vec!["zeno-daemon", "report"], 130, 120)),
            (150, ("codex", vec!["codex", "exec", "hi"], 130, 120)),
            (160, ("sh", vec!["/bin/sh", "-c", "\"$ZENO_DAEMON\" report"], 150, 120)),
            (170, ("zeno-daemon", vec!["zeno-daemon", "report"], 160, 120)),
            (180, ("codex", vec!["codex", "exec", "hi"], 110, 180)),
            (190, ("sh", vec!["/bin/sh", "-c", "\"$ZENO_DAEMON\" report"], 180, 180)),
            (195, ("zeno-daemon", vec!["zeno-daemon", "report"], 190, 180)),
        ]));
        let daemon = HashSet::from([2]);
        let own = nearest(140, &daemon, &table, &manifests()).unwrap();
        assert_eq!((own.pid, own.group), (110, 110), "the helper is the pane's codex's");
        let nested = nearest(170, &daemon, &table, &manifests()).unwrap();
        assert_eq!((nested.pid, nested.group), (150, 120));
        let exec_d = nearest(195, &daemon, &table, &manifests()).unwrap();
        assert_eq!((exec_d.pid, exec_d.group), (180, 180));
    }

    /// Codex 0.160.0's shared app-server, as measured on macOS: pane A's shell 100 runs `codex`
    /// 110, which starts the server 120 as its child in a group of its own. The server runs the
    /// hooks and commands of A's session and of pane B's `codex` 210 alike, all with A's
    /// environment. Walking past it would find 110 for B's report 160 too, so the walk stops at it,
    /// and still does once A has exited and the server is launchd's.
    #[test]
    fn a_walk_stops_at_a_shared_server_whoever_started_it() {
        let server = || {
            vec![
                "/Users/me/.codex/packages/app-server-daemon/releases/0.160.0/bin/codex",
                "app-server",
                "--listen",
                "unix://",
                "--managed-daemon",
            ]
        };
        let rows = |server_parent: u32| {
            Table(HashMap::from([
                (100, ("zsh", vec!["-zsh"], 2, 100)),
                (110, ("codex", vec!["codex"], 100, 110)),
                (120, ("codex", server(), server_parent, 120)),
                (130, ("sh", vec!["/bin/sh", "-c", "\"$ZENO_DAEMON\" report"], 120, 130)),
                (140, ("zeno-daemon", vec!["zeno-daemon", "report"], 130, 130)),
                (150, ("zsh", vec!["/bin/zsh", "-c", "report --waiting"], 120, 150)),
                (160, ("zeno-daemon", vec!["zeno-daemon", "report"], 150, 150)),
                (200, ("zsh", vec!["-zsh"], 2, 200)),
                (210, ("codex", vec!["codex"], 200, 210)),
            ]))
        };
        let daemon = HashSet::from([2]);
        for (table, when) in [(rows(110), "while A runs"), (rows(1), "once A has exited")] {
            for report in [140, 160] {
                let Some(Sender::Server(server)) =
                    sender_with(report, &daemon, &table, &manifests())
                else {
                    panic!("report {report} {when} was not stopped at the server");
                };
                assert_eq!((server.pid, server.agent.as_str()), (120, "codex"), "{when}");
                let refusal = server.refusal(Asked::Report);
                assert!(refusal.starts_with("this report came through"), "{refusal}");
                assert!(refusal.contains("`codex app-server` (pid 120)"), "{refusal}");
                let request = server.refusal(Asked::Request);
                assert!(request.starts_with("this request came through"), "{request}");
                assert!(refusal.contains("codex features disable daemon_auto_start"), "{refusal}");
            }
        }
    }

    /// What a walk costs on this machine, from this test up through whatever ran it - when run
    /// from inside an agent, up to that agent - printed for a person to read. A statusline
    /// reports every few seconds, and the walk runs before the session's lock is taken.
    #[test]
    fn a_walk_up_this_machines_process_tree_costs_little() {
        let manifests = manifests();
        let walks = 100;
        let started = std::time::Instant::now();
        for _ in 0..walks {
            let _ = sender_with(std::process::id(), &HashSet::new(), &System, &manifests);
        }
        let each = started.elapsed() / walks;
        println!("one walk up this machine's process tree took {each:?}");
        assert!(each < Duration::from_millis(50), "a walk took {each:?}");
    }

    #[test]
    fn a_walk_that_finds_no_agent_answers_nothing() {
        let daemon = HashSet::from([2]);
        assert_eq!(nearest(90, &daemon, &table(), &manifests()), None, "an orphan");
        assert_eq!(nearest(10, &daemon, &table(), &manifests()), None, "a shell");
        assert_eq!(nearest(99, &daemon, &table(), &manifests()), None, "unreadable");
        let ends = HashSet::from([2, 30]);
        assert_eq!(nearest(40, &ends, &table(), &manifests()), None, "an agent above the end");
    }
}
