//! One ssh master per remote daemon, and the local socket path it forwards.
//!
//! The whole of "local and remote in one window" at the transport layer. A remote daemon
//! speaks the same protocol on the same kind of socket a local one does, so forwarding that
//! socket to a path on this machine leaves every layer above unable to tell the difference:
//! the follower, every request and every pane's bridge take a socket path and none of them
//! inspects it. The bet was made against herdr, where the same recordings against a Linux
//! daemon differed in nothing (`docs/observations/herdr-0.8.0.md` section 8), and
//! `./dev --ssh` holds zeno-daemon to it.
//!
//! Transport only, with nothing daemon-shaped in it. What lives on the far end of the socket
//! is the adapter's business; what this owns is a child process, a path, and the promise that
//! the path keeps working.
//!
//! [`Remote`] is the same connection put to a third use: running a command on the far machine
//! and copying a file to it, so that Zeno can put its own daemon over there rather than
//! attaching whatever somebody installed. What it copies and what it runs are the caller's
//! business - this crate stays a child process, a path, and the promise that the path keeps
//! working.
//!
//! [`TrafficConnection`] is a second connection to the same machine, for files and command output,
//! so that no key waits behind them. [`copy`] moves files and folders between machines.
//!
//! [`Reverse`] is the connection's other direction: a socket on this machine made to answer at a
//! path over there, which is how a program on the far machine reaches the window that drew it.

pub mod copy;
mod latency;
mod remote;
mod route;
mod traffic;
pub mod transfer;
mod tunnel;
mod wake;

/// `program`, set to keep the caller's descriptors out of it. An ssh master outlives the call
/// that started it, so a socket the caller held at that moment would otherwise stay open inside
/// it, and the caller's peer would never see that connection end.
fn sealed_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    zeno_descriptors::seal_on_exec(&mut command);
    command
}

pub use latency::{LinkTimes, RoundTrips};
pub use remote::{Platform, Remote, quoted};
pub use route::{Connection, Interfaces, Routes, SystemRoutes};
pub use traffic::{Lease, TrafficConnection};
pub use tunnel::end_master_at;
pub use tunnel::{
    Failure, FailureKind, Forward, MasterIdentity, MasterProbe, Probe, Report, Reverse, State,
    Tunnel, WindowForward, connect_streamlocal, master_arguments, remote_environment,
    remote_environment_classified, reverse_arguments,
};
pub use wake::{ClockReading, SleepClock, SystemClock};
