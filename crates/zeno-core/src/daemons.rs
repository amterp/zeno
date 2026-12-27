//! What Zeno wrote down about a daemon it started, so a later launch can find it again.
//!
//! `zeno window` says which daemons *this* window is attached to. It cannot say which
//! daemons are on this machine that nothing is attached to, and those are the ones that
//! accumulate: twenty alive on one machine, nineteen holding nothing, one holding somebody's
//! work - and the live one was neither the oldest nor the youngest, so age picks wrong
//! (kan a_2InphPbdQ).
//!
//! `./dev --doctor` answers it by walking processes to sockets with `pgrep` and `lsof`. That
//! cannot be the answer here: it is two Unix tools in a build script, and this core is
//! portable by construction. What Zeno can do instead is write down what it started, which
//! nothing else knows: a daemon answers for itself once dialled, but only a list of sockets
//! says what there is to dial. herdr, the daemon Zeno ran first, could not even say which
//! process it was, so the pairing of a daemon with the work inside it existed only where Zeno
//! put it.
//!
//! **A record is a hint that gets checked, never an answer.** It says a daemon was started on
//! this socket; whether one is there now is settled by dialing, and a record that names a
//! socket nothing answers on cannot tell a daemon that exited from one that has gone
//! unreachable. So nothing here concludes anything about a daemon's liveness - it carries the
//! socket, and [`crate::intent`]'s adapter asks.
//!
//! **What this must never become is a reaper.** A process holding somebody's live agent is the
//! wrong thing to end on a schedule, in a tool whose whole promise is that agents outlive the
//! app. The record exists so that ending one is deliberate, and refusing to automate that is
//! the point rather than an omission (kan a_28YghIUw2).

use crate::diagnostics::log;
use crate::fields;

/// The version this format is on.
///
/// A file this Zeno does not understand is skipped rather than guessed at, the same terms as
/// the saved arrangement and the name registry. What that costs is one daemon missing from a
/// census, which is a smaller loss than a census that says something wrong.
const VERSION: i64 = 1;

/// How many daemons are worth remembering.
///
/// A record is a few hundred bytes, so this is about a directory somebody opens rather than
/// about space - and about a census staying readable, which is the whole point of it. The same
/// number the saved arrangements keep, for the same reason.
pub const KEPT: usize = 20;

/// One daemon Zeno started, as the file remembers it.
///
/// Started rather than attached. Zeno adopts a daemon that is already answering, and an
/// adopted one is somebody else's to account for - `zeno window` names it while this window
/// is using it, and Zeno has no standing to tell you what it holds after that.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Started {
    /// The socket it binds, which is the handle for everything anyone can do to it.
    ///
    /// Also the identity: two records naming one socket are one daemon written down twice, and
    /// a daemon restarted on the same socket replaces its own record rather than adding one.
    pub socket: String,

    /// When it was started, in seconds since the epoch. Zero when the record does not say.
    ///
    /// Not what decides anything. Age is exactly the thing that picked the wrong process on
    /// the machine this card was raised from, and it is here so a reader can recognise a
    /// daemon they remember starting rather than so anything can sort by it.
    pub started: u64,
}

/// A record as it goes into a file.
pub fn to_toml(started: &Started) -> String {
    let mut root = toml::Table::new();
    root.insert("version".to_string(), toml::Value::Integer(VERSION));
    root.insert("socket".to_string(), toml::Value::String(started.socket.clone()));
    root.insert(
        "started".to_string(),
        toml::Value::Integer(i64::try_from(started.started).unwrap_or(i64::MAX)),
    );
    toml::to_string_pretty(&toml::Value::Table(root))
        .unwrap_or_else(|error| panic!("a daemon record should always render as TOML: {error}"))
}

/// What one file says, or nothing when it says nothing usable.
///
/// `None` rather than an error, because every caller does the same thing about it: a record
/// that will not read is one daemon left out of a census, and a census that refused to answer
/// at all because one file was corrupt would be worse. The reason goes to the log, where
/// somebody chasing a daemon they cannot find will look.
pub fn from_toml(record: &str) -> Option<Started> {
    let table: toml::Table = match record.parse() {
        Ok(table) => table,
        Err(error) => {
            log::warn(
                "daemons.record.unreadable",
                fields! {
                    "detail" => error.to_string(),
                    "impact" => "one daemon Zeno started is left out of `zeno daemons`, so \
                                 somebody deciding what to end will not be shown it",
                    "check" => "the file under ~/.zeno/state/daemons/; it is Zeno's own and \
                                deleting it costs only this row",
                },
            );
            return None;
        }
    };
    if table.get("version").and_then(toml::Value::as_integer) != Some(VERSION) {
        return None;
    }
    let socket = table.get("socket")?.as_str()?.to_string();
    if socket.is_empty() {
        return None;
    }
    let started = table
        .get("started")
        .and_then(toml::Value::as_integer)
        .and_then(|seconds| u64::try_from(seconds).ok())
        .unwrap_or_default();
    Some(Started { socket, started })
}

/// Which of the records already written this socket belongs to, if any.
///
/// The socket is the identity, so a daemon restarted on the same path rewrites its own row
/// rather than adding a second. `records` is whatever was read out of the directory, paired
/// with wherever each one came from.
pub fn holding<'a, K>(records: &'a [(K, Started)], socket: &str) -> Option<&'a K> {
    records.iter().find(|(_, started)| started.socket == socket).map(|(where_it_is, _)| where_it_is)
}

/// Which records to drop so that writing one more leaves [`KEPT`] of them.
///
/// Oldest first, by what the record itself says rather than by when the file was touched: a
/// census is about daemons and not about files, and a record rewritten by a restart would
/// otherwise look like the newest thing in the directory.
///
/// Bounded on write rather than swept on read, so that reading a census changes nothing. A
/// read verb that quietly deleted records would be one nobody could run twice and compare.
pub fn beyond_the_bound<K: Clone>(records: &[(K, Started)]) -> Vec<K> {
    if records.len() < KEPT {
        return Vec::new();
    }
    let mut by_age: Vec<&(K, Started)> = records.iter().collect();
    by_age.sort_by_key(|(_, started)| started.started);
    by_age
        .into_iter()
        .take(records.len() + 1 - KEPT)
        .map(|(where_it_is, _)| where_it_is.clone())
        .collect()
}

/// Whether the daemon a record names is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Dialed, and it replied.
    Answering,
    /// Its socket file is there and nothing answers on it - a daemon that exited without
    /// tidying up after itself.
    Silent,
    /// No socket file left at all, which is the one case that cannot be resolved from here: a
    /// daemon whose socket path was deleted out from under it is still running and unreachable,
    /// and looks exactly like one that ended.
    Gone,
    /// A herdr daemon, which a Zeno from before zeno-daemon started and wrote down here.
    /// Something still listens on its socket, so it is running, keeping its panes alive, and
    /// no window of this Zeno shows them.
    Herdr,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Answering => "answering",
            State::Silent => "silent",
            State::Gone => "gone",
            State::Herdr => "herdr",
        }
    }
}

/// What a census learned about the panes a daemon holds.
///
/// Three answers rather than a count that is zero when nothing was learned: the use of a census
/// is deciding what to end, and "holds nothing" is the one answer that says it is safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holding {
    /// The daemon said what it holds.
    Known { panes: u32, directories: Vec<String> },
    /// The daemon answered its handshake and then could not be asked what it holds, for the
    /// reason given. It may hold live agents.
    Unknown(String),
    /// Not asked, because the daemon did not answer or is not a zeno-daemon.
    NotAsked,
}

/// What a daemon named in a record turned out to be doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Census {
    pub socket: String,
    pub started: u64,
    pub state: State,
    pub holding: Holding,
    /// The daemon's own build, as it said when dialed; empty for one that did not answer.
    pub version: String,
}

/// The four questions a census puts to a socket. What answers them needs a connection, which
/// this core has none of: the window's client and the CLI each supply their own.
pub trait Dial {
    /// Whether a file is there at all.
    fn exists(&self, socket: &str) -> bool;
    /// Whether anything accepts a connection, without speaking to it.
    fn listening(&self, socket: &str) -> bool;
    /// The daemon's build, when it answers zeno-daemon's handshake.
    fn welcome(&self, socket: &str) -> Option<String>;
    /// How many panes an answering daemon holds and the directory of each, or why that could not
    /// be learned.
    fn holding(&self, socket: &str) -> Result<(u32, Vec<String>), String>;
}

/// Every daemon in `records`, with what it is doing now.
///
/// The dial is the point. A record says a daemon was started on a socket, and only asking says
/// whether one is there - so nothing here reports liveness from the file, and a record that
/// cannot be checked reads as [`State::Gone`] rather than as an absence.
///
/// Newest first, which is the order somebody scanning for the daemon they just started wants.
/// Not an ordering anything should act on: age picked the wrong process on the machine that
/// prompted this.
pub fn census(records: impl IntoIterator<Item = Started>, dial: &impl Dial) -> Vec<Census> {
    let mut found: Vec<Census> = records.into_iter().map(|record| look(record, dial)).collect();
    found.sort_by(|left, right| {
        right.started.cmp(&left.started).then_with(|| left.socket.cmp(&right.socket))
    });
    found
}

/// One record, checked.
pub fn look(record: Started, dial: &impl Dial) -> Census {
    let mut version = String::new();
    let state = if !dial.exists(&record.socket) {
        State::Gone
    } else if is_herdr(&record.socket) {
        // Never sent zeno-daemon's handshake, which herdr would not answer: a listener is
        // all there is to learn from it.
        if dial.listening(&record.socket) { State::Herdr } else { State::Silent }
    } else if let Some(built) = dial.welcome(&record.socket) {
        version = built;
        State::Answering
    } else {
        State::Silent
    };
    let holding = if state == State::Answering {
        match dial.holding(&record.socket) {
            Ok((panes, directories)) => {
                Holding::Known { panes, directories: each_directory_once(directories) }
            }
            Err(why) => Holding::Unknown(why),
        }
    } else {
        Holding::NotAsked
    };
    Census { socket: record.socket, started: record.started, state, holding, version }
}

/// The directories panes are in, first met first, without the empty one of a canvas.
fn each_directory_once(directories: Vec<String>) -> Vec<String> {
    let mut named = std::collections::HashSet::new();
    directories
        .into_iter()
        .filter(|directory| !directory.is_empty() && named.insert(directory.clone()))
        .collect()
}

/// Whether `socket` is where a Zeno from before zeno-daemon had herdr listen, which was
/// always a file of this name.
fn is_herdr(socket: &str) -> bool {
    std::path::Path::new(socket).file_name().is_some_and(|name| name == "herdr.sock")
}
