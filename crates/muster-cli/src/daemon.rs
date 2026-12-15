//! Reaching this machine's muster-daemon, rather than a window.
//!
//! `muster msg` always comes here, since messaging has to work with no window open, and the pane
//! verbs come here when no window answers (`windowless`). Both find the daemon the same way and
//! fail in the same words, except that `muster msg` starts this install's daemon when none runs
//! (`starting`).

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use muster_daemon_launch::responsibility;
use muster_daemon_proto::connection::{self, HandshakeError};
use muster_daemon_proto::{self as proto, ConnectionKind, install};

use crate::{Trouble, environment};

/// Names the daemon a pane runs on; every pane Muster makes has it.
pub const SOCKET: &str = "MUSTER_DAEMON_SOCKET";

/// The daemon asked here, as a refusal names it.
pub(crate) const OURS: &str = "this machine's muster-daemon";

/// How long connecting to the daemon may take: a daemon accepts in milliseconds.
const CONNECT_PATIENCE: Duration = Duration::from_secs(5);

/// How long writing to the daemon may stall. A daemon reads what it is sent as it arrives, even
/// a message at the size limit, so a write stalled this long is to a daemon that stopped reading.
const SENDING_PATIENCE: Duration = Duration::from_secs(10);

/// Writes `message` to the daemon at `socket`, giving up once the daemon has taken none of it
/// for [`SENDING_PATIENCE`]. Past the handshake a connection has no bound of its own, and a
/// daemon that stopped reading - stopped, or stuck - would hold a write too large for the
/// socket's buffer, and whoever ran it, for ever.
pub(crate) fn send(
    stream: &mut UnixStream,
    socket: &Path,
    message: &impl prost::Message,
) -> Result<(), Trouble> {
    let _ = stream.set_write_timeout(Some(SENDING_PATIENCE));
    connection::send(stream, message).map_err(|error| match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            Trouble::Unreachable(format!(
                "the muster-daemon at {} stopped reading partway through this request, and \
                 took no more of it in {}s, so it was not sent. A daemon that is stopped or \
                 stuck does this; `muster daemons` says whether it answers.",
                socket.display(),
                SENDING_PATIENCE.as_secs()
            ))
        }
        _ => Trouble::Unreachable(format!("{}: {error}", socket.display())),
    })
}

/// Reads from the daemon at `socket` until the answer to a request arrives, skipping anything
/// else it sends, and gives up once `patience` has passed since the first read. The bound is on
/// the whole answer, not on each read, so a daemon sending other messages cannot hold it.
pub(crate) fn answer_within(
    stream: &mut UnixStream,
    socket: &Path,
    patience: Option<Duration>,
) -> Result<proto::Answer, Trouble> {
    let deadline = patience.map(|patience| Instant::now() + patience);
    let too_slow = || {
        Trouble::Unanswered(format!(
            "the muster-daemon at {} did not answer within {:?}.",
            socket.display(),
            patience.unwrap_or_default()
        ))
    };
    let _ = stream.set_read_timeout(None);
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(too_slow());
            }
            let _ = stream.set_read_timeout(Some(left));
        }
        match connection::receive::<proto::ControlMessage>(stream) {
            Ok(Some(proto::ControlMessage {
                message: Some(proto::control_message::Message::Answer(answer)),
            })) => return Ok(answer),
            Ok(Some(_)) => {}
            Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
                return Err(too_slow());
            }
            Ok(None) | Err(_) => {
                return Err(Trouble::Unanswered(format!(
                    "the muster-daemon at {} hung up before answering.",
                    socket.display()
                )));
            }
        }
    }
}

/// `$MUSTER_DAEMON_SOCKET`, which names the daemon a pane runs on, else this install's daemon
/// under Muster's home.
pub fn socket(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(socket) = environment.get(SOCKET).filter(|socket| !socket.is_empty()) {
        return Some(PathBuf::from(socket));
    }
    environment::muster_home(environment).map(|home| install::socket_path(Path::new(&home)))
}

/// The same, or why there is none to ask.
pub fn socket_or_refusal(environment: &BTreeMap<String, String>) -> Result<PathBuf, Trouble> {
    socket(environment).ok_or_else(|| {
        Trouble::Unreachable(format!(
            "no muster-daemon to ask: ${SOCKET} is not set and neither is $HOME."
        ))
    })
}

/// A connection of `kind` to the daemon at `socket`, past its handshake.
pub fn connect(socket: &Path, kind: ConnectionKind) -> Result<UnixStream, Trouble> {
    connect_welcomed(socket, kind).map(|(stream, _)| stream)
}

/// [`connect`], with what the daemon said of itself: which protocol it speaks, among the rest.
pub fn connect_welcomed(
    socket: &Path,
    kind: ConnectionKind,
) -> Result<(UnixStream, muster_daemon_proto::Welcome), Trouble> {
    open(socket, kind).map_err(|missed| match missed {
        Missed::Nobody(error) => nobody_at(socket, &error),
        Missed::Otherwise(trouble) => trouble,
    })
}

/// The app macOS charges each answering daemon's panes to, by the daemon's socket, where that app
/// is gone.
pub(crate) fn gone_apps(daemons: &muster_proto::Daemons) -> BTreeMap<String, PathBuf> {
    // Each is dialed again for its pid, and nowhere else is there an app to ask about.
    if !cfg!(target_os = "macos") {
        return BTreeMap::new();
    }
    let gone = |socket: &str| {
        let (_, welcome) = connect_welcomed(Path::new(socket), ConnectionKind::Control).ok()?;
        let app = responsibility::app_gone(welcome.pid)?;
        Some((socket.to_string(), responsibility::bundle_of(&app).to_path_buf()))
    };
    let answering = daemons.daemons.iter().filter(|daemon| daemon.state == "answering");
    answering.filter_map(|daemon| gone(&daemon.socket)).collect()
}

/// What `muster msg` needs to start this machine's daemon when it finds none running.
#[derive(Debug, Clone, Copy)]
pub struct MayStart<'a> {
    pub environment: &'a BTreeMap<String, String>,
    pub json: bool,
}

/// [`connect_welcomed`], starting this machine's daemon first when nothing listens on `socket`
/// (MIP-4, section 1; Fencil: muster-msg-in-daemon-crate). Tried only after a connection fails, so
/// a daemon that is running costs
/// nothing extra.
pub fn connect_or_start(
    socket: &Path,
    kind: ConnectionKind,
    may: MayStart,
) -> Result<(UnixStream, muster_daemon_proto::Welcome), Trouble> {
    match open(socket, kind) {
        Ok(connected) => Ok(connected),
        Err(Missed::Otherwise(trouble)) => Err(trouble),
        Err(Missed::Nobody(error)) => {
            crate::starting::start(socket, &error, may)?;
            connect_welcomed(socket, kind)
        }
    }
}

/// Why a connection was not made.
enum Missed {
    /// Nothing listens there: no socket file, or one a daemon left behind when it ended.
    Nobody(std::io::Error),
    Otherwise(Trouble),
}

fn open(
    socket: &Path,
    kind: ConnectionKind,
) -> Result<(UnixStream, muster_daemon_proto::Welcome), Missed> {
    let client = format!("muster {}", env!("CARGO_PKG_VERSION"));
    // Connected here rather than by `connection::connect`, which keeps only the error's words:
    // a sandbox refusing the socket is not a daemon that is not running. Bounded, since on Linux
    // a connect to a daemon whose queue is full waits until it accepts.
    let connected = muster_frame::connect::connect_within(socket, CONNECT_PATIENCE);
    let mut stream = connected.map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            Missed::Nobody(error)
        }
        // A daemon holds the socket and has stopped accepting: starting another would not help.
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            Missed::Otherwise(Trouble::Unreachable(format!(
                "the muster-daemon at {} is taking no connections ({error}). A daemon that is \
                 stopped or stuck does this once its queue is full; `muster daemons` says \
                 whether it answers.",
                socket.display()
            )))
        }
        std::io::ErrorKind::PermissionDenied => {
            Missed::Otherwise(Trouble::Unreachable(crate::dial::not_permitted(
                &format!("the muster-daemon at {}", socket.display()),
                &error,
            )))
        }
        _ => Missed::Otherwise(nobody_at(socket, &error)),
    })?;
    // Bounded, so a daemon that accepts and never answers - stopped, or deadlocked - fails the
    // verb within seconds rather than holding it, and whoever ran it, for ever.
    let welcome =
        muster_daemon_launch::handshake(&mut stream, socket, kind, &client).map_err(|error| {
            Missed::Otherwise(match error {
                HandshakeError::Refused(refused) => Trouble::Refused(format!(
                    "the muster-daemon at {} would not talk to this muster: {}",
                    socket.display(),
                    refused.reason
                )),
                HandshakeError::Unreachable(why)
                | HandshakeError::Garbled(why)
                | HandshakeError::Stalled(why) => Trouble::Unreachable(format!(
                    "no muster-daemon answered at {} ({why}). One runs while Muster does; set \
                 ${SOCKET} to reach another.",
                    socket.display()
                )),
            })
        })?;
    Ok((stream, welcome))
}

fn nobody_at(socket: &Path, error: &std::io::Error) -> Trouble {
    Trouble::Unreachable(format!(
        "no muster-daemon answered at {} ({error}). One runs while Muster does; set ${SOCKET} \
         to reach another.",
        socket.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that keeps sending something other than the answer is given up on once the
    /// patience has passed: were the bound on each read, every message it sent would start it
    /// again.
    #[test]
    fn a_daemon_sending_everything_but_the_answer_is_given_up_on() {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let event = proto::ControlMessage {
                message: Some(proto::control_message::Message::Event(proto::Event::default())),
            };
            while connection::send(&mut theirs, &event).is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let began = Instant::now();
        let given_up =
            answer_within(&mut ours, Path::new("daemon.sock"), Some(Duration::from_millis(300)));
        assert!(
            matches!(&given_up, Err(Trouble::Unanswered(why)) if why.contains("did not answer")),
            "{given_up:?}"
        );
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    }
}
