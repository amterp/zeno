//! The daemon's own log (MIP-3 section 1, Fencil: daemon-own-log-and-follow-stream): a file beside
//! its socket that it keeps bounded
//! itself, and the same records handed to any control connection that follows them.
//!
//! Never a run's log. A daemon outlives the run that started it, so a run's file would stop
//! describing it the moment that run ended, and would grow or dangle after. An app that wants
//! the daemon's side in its run's timeline follows the log over its control connection, which
//! reaches a daemon on a devenv the same way as one on this machine.
//!
//! What a person typed is never in it: nothing in the daemon logs input's content, and
//! `ZENO_LOG_INPUT` does not change that here.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use prost::Message;
use zeno_core::diagnostics::clock::format_iso8601;
use zeno_core::diagnostics::log::{self, LogLevel, LogRecord, LogSink};
use zeno_core::diagnostics::sink;
use zeno_daemon_proto as proto;

use crate::control::Outbox;

/// Past this the file is rotated to `<name>.log.1`, replacing the one before: at most twice this
/// on disk.
const FILE_BYTES: u64 = 64 << 20;

/// How many records the daemon holds for a client that starts following.
const KEPT: usize = 1000;

/// The most records one `ReadPluginLog` is answered with.
const PLUGIN_RECORDS: usize = 10_000;

/// The file beside a daemon's socket: `~/.zeno/daemon/<install>.log`.
pub(crate) fn path_for(socket: &Path) -> PathBuf {
    socket.with_extension("log")
}

/// Where the log at `path` is rotated to: `<name>.log.1`.
fn rotated_path(path: &Path) -> PathBuf {
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

/// The newest `last` records about a plugin in the log at `path` and the file it was last
/// rotated to, oldest first, as written: each whose `plugin` field is `name`, or that has one when
/// `name` is empty, and at `level` or above when one is given. At most [`PLUGIN_RECORDS`]. An
/// error says which file could not be read.
///
/// Read without the log's lock, which every thread's records wait on: a record being written as
/// this reads is skipped.
pub(crate) fn plugin_records(
    path: &Path,
    name: &str,
    level: Option<LogLevel>,
    last: usize,
) -> Result<Vec<String>, String> {
    plugin_records_reading(path, name, level, last, || {})
}

fn plugin_records_reading(
    path: &Path,
    name: &str,
    level: Option<LogLevel>,
    last: usize,
    between: impl FnMut(),
) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct About {
        level: String,
        plugin: Option<String>,
    }
    let last = last.min(PLUGIN_RECORDS);
    if last == 0 {
        return Ok(Vec::new());
    }
    // Fields are written unescaped as `"key":"value"`, and a plugin's name needs no escaping, so
    // this passes every record of the plugin and few others, which parsing then rules out.
    let mentions = if name.is_empty() {
        "\"plugin\":\"".to_string()
    } else {
        format!("\"plugin\":\"{name}\"")
    };
    let (older, newer) = both_files(path, between)
        .map_err(|error| format!("the log at {} could not be read: {error}", path.display()))?;
    let mut kept = VecDeque::with_capacity(last);
    for bytes in [older, newer] {
        for line in String::from_utf8_lossy(&bytes).lines().filter(|line| line.contains(&mentions))
        {
            let Ok(about) = serde_json::from_str::<About>(line) else { continue };
            let named = about.plugin.is_some_and(|plugin| name.is_empty() || plugin == name);
            let loud_enough = level.is_none_or(|least| {
                LogLevel::parse(&about.level).is_some_and(|written| written >= least)
            });
            if named && loud_enough {
                if kept.len() == last {
                    kept.pop_front();
                }
                kept.push_back(line.to_string());
            }
        }
    }
    Ok(kept.into())
}

/// The file the log at `path` was rotated to and the log itself, as bytes, either empty when
/// missing. A rotation between the two reads would leave the file that was the log read as
/// neither, so the log read must be the file that was the log before the rotated one was read,
/// or both are read again. `between` runs between the two reads, for a test to rotate in.
fn both_files(path: &Path, mut between: impl FnMut()) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;
    let present = |read: std::io::Result<Vec<u8>>| match read {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    };
    let identity = |path: &Path| match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.ino())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let mut tries = 0;
    loop {
        tries += 1;
        let before = identity(path)?;
        let older = present(std::fs::read(rotated_path(path)))?;
        between();
        let (newer, read) = match File::open(path) {
            Ok(mut file) => {
                let read = Some(file.metadata()?.ino());
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                (bytes, read)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Err(error) => return Err(error),
        };
        // Each intervening rotation means a full file was written, so stop after three tries.
        if read == before || tries == 3 {
            return Ok((older, newer));
        }
    }
}

/// The last record of a log whose daemon never said it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LastRecord {
    pub(crate) time: String,
    pub(crate) event: String,
}

#[derive(serde::Deserialize)]
struct Logged {
    time: String,
    pid: i32,
    event: String,
    serving_pid: Option<String>,
    last_record_at: Option<String>,
    last_event: Option<String>,
}

const STARTED: &str = "daemon.started";
const SERVING: &str = "daemon.handoff.serving";
const RESUMED: &str = "daemon.handoff.resumed";
const STOPPED: &str = "daemon.stopped";
const FAILED: &str = "daemon.failed";
/// A rotation carries the last serving PID and its last record into the new file. An empty
/// `serving_pid` means no run was open. Older continuations use the writer PID.
const CONTINUED: &str = "daemon.log.continued";

/// The daemon that last served, if it has no recorded ending.
#[derive(Debug, PartialEq, Eq)]
struct Running {
    pid: i32,
    last: LastRecord,
}

fn running_in_files(path: &Path) -> Option<Running> {
    let mut scan = EndScan::default();
    for file in [path.to_path_buf(), rotated_path(path)] {
        if let Ok(bytes) = std::fs::read(file)
            && let Some(ending) = scan.read(&String::from_utf8_lossy(&bytes))
        {
            return match ending {
                Ending::Unsaid(run) => Some(run),
                Ending::Said | Ending::Unknown => None,
            };
        }
    }
    None
}

/// How the daemon that last served ended, as far as a log says.
#[derive(Debug, PartialEq, Eq)]
enum Ending {
    Said,
    Unsaid(Running),
    /// A continuation record says there was no run known to be open at rotation.
    Unknown,
}

#[derive(Default)]
struct EndScan {
    ended: Vec<i32>,
    newest: BTreeMap<i32, LastRecord>,
}

impl EndScan {
    /// Scan backward to the newest record identifying the daemon that served. A failed
    /// start or handoff can leave records from another PID, whose ending does not count.
    fn read(&mut self, log: &str) -> Option<Ending> {
        for line in log.lines().rev() {
            let Ok(Logged { time, pid, event, serving_pid, last_record_at, last_event }) =
                serde_json::from_str(line)
            else {
                continue;
            };
            if event == CONTINUED
                && let Some(serving_pid) = serving_pid
            {
                let Ok(pid) = serving_pid.parse() else { return Some(Ending::Unknown) };
                let last =
                    last_record_at.zip(last_event).map(|(time, event)| LastRecord { time, event });
                return self.ending(pid, last);
            }
            if matches!(event.as_str(), STOPPED | FAILED) {
                self.ended.push(pid);
            }
            let sets_serving = matches!(event.as_str(), STARTED | SERVING | RESUMED | CONTINUED);
            self.newest.entry(pid).or_insert(LastRecord { time, event });
            if sets_serving {
                return self.ending(pid, None);
            }
        }
        None
    }

    fn ending(&mut self, pid: i32, last: Option<LastRecord>) -> Option<Ending> {
        if self.ended.contains(&pid) {
            Some(Ending::Said)
        } else {
            self.newest.remove(&pid).or(last).map(|last| Ending::Unsaid(Running { pid, last }))
        }
    }
}

/// The log of this process, for the records written whatever its level.
static LOG: OnceLock<Arc<DaemonLog>> = OnceLock::new();

/// Logs `event`, one of a run's lifecycle records, at info and whatever `ZENO_LOG_LEVEL` says:
/// the next daemon reads them to tell a stop from a kill ([`unended`]), and at a level above
/// info a stop would otherwise read as one.
pub(crate) fn lifecycle(event: &str, fields: BTreeMap<String, String>) {
    match LOG.get() {
        Some(log) => log.write(&this_process(event, fields)),
        None => log::info(event, fields),
    }
}

/// Logs `event` as [`lifecycle`] does, and writes nothing after it: the daemon's word that it
/// stopped, which has to be the last record of its run whatever a thread still running logs. In
/// one hold of the log's lock, since a record written between the two could rotate the log and
/// leave the new file saying this daemon's run goes on.
pub(crate) fn last(event: &str, fields: BTreeMap<String, String>) {
    match LOG.get() {
        Some(log) => log.write_then(&this_process(event, fields), true),
        None => log::info(event, fields),
    }
}

/// Writes a warning to the file once this daemon's log is sealed, when the daemon that has taken
/// over writes it.
pub(crate) fn warn_after_seal(event: &str, fields: BTreeMap<String, String>) {
    let Some(log) = LOG.get() else { return };
    let record = LogRecord { level: LogLevel::Warn, ..this_process(event, fields) };
    log.append_without_rotating(&[sink::line(&record).trim_end_matches('\n').to_string()]);
}

/// The number of the last record this process has written, or zero for none.
#[cfg(debug_assertions)]
pub(crate) fn last_number() -> u64 {
    LOG.get().map_or(0, |log| log.inner().span().1)
}

fn this_process(event: &str, fields: BTreeMap<String, String>) -> LogRecord {
    let pid = i32::try_from(std::process::id()).unwrap_or_default();
    LogRecord::now(LogLevel::Info, PROCESS, pid, event, fields)
}

/// What every record says its process is.
const PROCESS: &str = "daemon";

#[derive(Debug)]
pub(crate) struct DaemonLog {
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    file: Rotating,
    /// The last [`KEPT`] records, by number.
    kept: VecDeque<(u64, Arc<str>)>,
    next: u64,
    followers: Vec<Outbox>,
    /// The first record kept from the file while another daemon writes it: from a handoff's
    /// commit on the daemon handing over, and until it on the daemon taking over.
    withheld_from: Option<u64>,
    /// Where a daemon taking over writes each record until its commit ([`handed_over_path`]),
    /// so a daemon that fails before then leaves them for the one handing over to take in.
    handing_over: Option<File>,
    /// The daemon has said it stopped ([`last`]).
    sealed: bool,
}

/// Beside the log's file: `<name>.log.handoff`.
fn handed_over_path(log: &Path) -> PathBuf {
    let mut path = log.as_os_str().to_owned();
    path.push(".handoff");
    PathBuf::from(path)
}

impl DaemonLog {
    /// Starts the log beside the socket and sends every record of this process to it, unless
    /// `ZENO_LOG=0` turns logging off. `ZENO_LOG_LEVEL` sets the level, as for every Zeno
    /// process. Called once the daemon holds its socket's lock, which makes it the file's only
    /// writer - or, with `withheld`, by a daemon taking over from the one that does: its records
    /// stay out of the file until [`DaemonLog::write_file`].
    pub(crate) fn start(socket: &Path, withheld: bool) -> Option<Arc<DaemonLog>> {
        if std::env::var("ZENO_LOG").as_deref() == Ok("0") {
            return None;
        }
        let level = std::env::var("ZENO_LOG_LEVEL")
            .ok()
            .and_then(|name| LogLevel::parse(&name))
            .unwrap_or(LogLevel::Debug);
        let file = if withheld {
            Rotating::closed(path_for(socket), FILE_BYTES)
        } else {
            Rotating::open(path_for(socket), FILE_BYTES)
        };
        let log = Arc::new(DaemonLog::new(file));
        if withheld {
            log.withhold_file();
            let mut inner = log.inner();
            inner.handing_over = File::options()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(handed_over_path(&inner.file.path))
                .ok();
        }
        let _ = LOG.set(Arc::clone(&log));
        log::install(Box::new(Sink(Arc::clone(&log))), PROCESS, level);
        Some(log)
    }

    fn new(file: Rotating) -> DaemonLog {
        DaemonLog {
            inner: Mutex::new(Inner {
                file,
                kept: VecDeque::with_capacity(KEPT),
                next: 1,
                followers: Vec::new(),
                withheld_from: None,
                handing_over: None,
                sealed: false,
            }),
        }
    }

    /// Recovered rather than reported when poisoned: reporting it would log, which is this.
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The prior serving daemon's last record, read before this daemon starts writing.
    pub(crate) fn previous_unended(&self) -> Option<LastRecord> {
        self.inner().file.running.as_ref().map(|run| run.last.clone())
    }

    fn write(&self, record: &LogRecord) {
        self.write_then(record, false);
    }

    /// Writes `record`, and with `seal` nothing after it.
    fn write_then(&self, record: &LogRecord, seal: bool) {
        let line = sink::line(record);
        let mut inner = self.inner();
        if inner.sealed {
            return;
        }
        inner.sealed = seal;
        if inner.withheld_from.is_none() {
            inner.file.append(line.as_bytes(), Some(record));
        } else if let Some(file) = &mut inner.handing_over {
            let _ = file.write_all(line.as_bytes());
        }
        let number = inner.next;
        inner.next += 1;
        let line: Arc<str> = line.trim_end_matches('\n').into();
        if !inner.followers.is_empty() {
            let frame = frame(number, &line);
            inner.followers.retain(|follower| follower.offer(Arc::clone(&frame)));
        }
        if inner.kept.len() == KEPT {
            inner.kept.pop_front();
        }
        inner.kept.push_back((number, line));
    }

    /// Hands `outbox` every record held after `after` (all of them when it is absent), then every
    /// record from now on. Returns the oldest record held and the newest written.
    pub(crate) fn follow(&self, outbox: &Outbox, after: Option<u64>) -> (u64, u64) {
        let mut inner = self.inner();
        for (number, line) in inner.replay(after) {
            if !outbox.offer(frame(number, &line)) {
                return inner.span();
            }
        }
        if !inner.followers.iter().any(|follower| follower.id == outbox.id) {
            inner.followers.push(outbox.clone());
        }
        inner.span()
    }

    /// Keeps records out of the file, which the daemon taking over writes from its commit.
    pub(crate) fn withhold_file(&self) {
        let mut inner = self.inner();
        inner.file.file = None;
        if inner.withheld_from.is_none() {
            inner.withheld_from = Some(inner.next);
        }
    }

    /// Writes to the file again, first the records kept from it that are still held.
    pub(crate) fn write_file(&self) {
        let mut inner = self.inner();
        let Some(from) = inner.withheld_from.take() else { return };
        inner.file.running = running_in_files(&inner.file.path);
        let withheld: Vec<Arc<str>> = inner
            .kept
            .iter()
            .filter(|(number, _)| *number >= from)
            .map(|(_, line)| Arc::clone(line))
            .collect();
        for line in withheld {
            inner.file.append(format!("{line}\n").as_bytes(), None);
        }
        if inner.handing_over.take().is_some() {
            let _ = std::fs::remove_file(handed_over_path(&inner.file.path));
        }
    }

    /// Removes what a daemon taking over left behind in an earlier handoff, before starting
    /// another: one whose old daemon was killed before it could take the records in, which a
    /// successor that never started would otherwise pass off as its own.
    pub(crate) fn forget_handed_over(&self) {
        let _ = std::fs::remove_file(handed_over_path(&self.inner().file.path));
    }

    /// Writes into the file what a daemon that failed to take over logged before it failed,
    /// and removes where it left it. Returns how many records that was.
    pub(crate) fn take_in_handed_over(&self) -> usize {
        let mut inner = self.inner();
        let path = handed_over_path(&inner.file.path);
        let Ok(records) = std::fs::read_to_string(&path) else { return 0 };
        let _ = std::fs::remove_file(&path);
        let mut count = 0;
        for line in records.lines().filter(|line| !line.is_empty()) {
            inner.file.append(format!("{line}\n").as_bytes(), None);
            count += 1;
        }
        count
    }

    /// Seals the log against any later records and returns what was withheld from the file since
    /// [`DaemonLog::withhold_file`], in order. Used once a handoff succeeds so the retiring
    /// daemon's post-commit records reach the successor's log file before this process exits.
    pub(crate) fn seal_withheld(&self) -> Vec<String> {
        let mut inner = self.inner();
        inner.sealed = true;
        let Some(from) = inner.withheld_from.take() else { return Vec::new() };
        inner
            .kept
            .iter()
            .filter(|(number, _)| *number >= from)
            .map(|(_, line)| line.to_string())
            .collect()
    }

    /// Appends records handed over by a retiring predecessor through this daemon's single log
    /// writer in one contiguous block, followed in the same lock hold by
    /// `daemon.handoff.predecessor_log` so readers can tell the handed-over block from this
    /// daemon's own records. Also replays the lines and marker to log followers.
    pub(crate) fn take_in_predecessor_log(&self, lines: &[String], from_pid: u32) {
        let mut inner = self.inner();
        if inner.sealed {
            return;
        }
        let mut count = 0usize;
        for raw in lines.iter().filter(|line| !line.is_empty()) {
            inner.append_raw(raw.trim_end_matches('\n'));
            count += 1;
        }
        if count > 0 {
            let mut fields = BTreeMap::new();
            fields.insert("from_pid".to_string(), from_pid.to_string());
            fields.insert("records".to_string(), count.to_string());
            let marker = sink::line(&this_process("daemon.handoff.predecessor_log", fields));
            inner.append_raw(marker.trim_end_matches('\n'));
        }
    }

    /// Fallback append when handing off to a successor that cannot receive trailing logs over the
    /// handoff link (or closed the link before acknowledging). Opens with `O_APPEND` and writes
    /// without rotating or emitting `daemon.log.continued` from the retiring daemon's pid.
    pub(crate) fn append_without_rotating(&self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let path = self.inner().file.path.clone();
        let Ok(mut file) = append_to(&path) else { return };
        let mut payload = String::new();
        for line in lines.iter().filter(|line| !line.is_empty()) {
            payload.push_str(line);
            payload.push('\n');
        }
        let _ = file.write_all(payload.as_bytes());
    }

    /// The file the log is written to.
    pub(crate) fn path(&self) -> PathBuf {
        self.inner().file.path.clone()
    }

    /// Stops handing records to a connection that has gone.
    pub(crate) fn unfollow(&self, connection: u64) {
        self.inner().followers.retain(|follower| follower.id != connection);
    }
}

impl Inner {
    fn append_raw(&mut self, line: &str) {
        if self.withheld_from.is_none() {
            self.file.append(format!("{line}\n").as_bytes(), None);
        } else if let Some(file) = &mut self.handing_over {
            let _ = file.write_all(format!("{line}\n").as_bytes());
        }
        let number = self.next;
        self.next += 1;
        let line: Arc<str> = line.into();
        if !self.followers.is_empty() {
            let frame = frame(number, &line);
            self.followers.retain(|follower| follower.offer(Arc::clone(&frame)));
        }
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back((number, line));
    }

    fn replay(&self, after: Option<u64>) -> Vec<(u64, Arc<str>)> {
        self.kept
            .iter()
            .filter(|(number, _)| after.is_none_or(|after| *number > after))
            .cloned()
            .collect()
    }

    fn span(&self) -> (u64, u64) {
        (self.kept.front().map_or(self.next, |(number, _)| *number), self.next - 1)
    }
}

fn frame(number: u64, line: &str) -> Arc<[u8]> {
    proto::ControlMessage {
        message: Some(proto::control_message::Message::LogLine(proto::LogLine {
            number,
            line: line.to_string(),
        })),
    }
    .encode_to_vec()
    .into()
}

struct Sink(Arc<DaemonLog>);

impl LogSink for Sink {
    fn write(&self, record: &LogRecord) {
        self.0.write(record);
    }
}

/// A file the daemon appends to and rotates itself once it passes its limit. Nothing else
/// holds it open, so a rename is all a rotation needs.
#[derive(Debug)]
struct Rotating {
    path: PathBuf,
    /// None when it could not be opened: the records still reach followers.
    file: Option<File>,
    size: u64,
    limit: u64,
    running: Option<Running>,
}

impl Rotating {
    fn open(path: PathBuf, limit: u64) -> Rotating {
        let mut rotating = Rotating::closed(path, limit);
        rotating.running = running_in_files(&rotating.path);
        rotating.reopen();
        rotating
    }

    /// Opened at the first record appended.
    fn closed(path: PathBuf, limit: u64) -> Rotating {
        Rotating { path, file: None, size: 0, limit, running: None }
    }

    /// Opens the file again, at the length it has: after a rotation that failed that is the
    /// full file, and counting it as empty would let it grow by another limit each time.
    fn reopen(&mut self) {
        self.file = append_to(&self.path).ok();
        self.size =
            self.file.as_ref().and_then(|file| file.metadata().ok()).map_or(0, |meta| meta.len());
    }

    /// Nowhere to report that any of this failed: it would be a record in this same file. So a
    /// failure costs records and never the bound. A file that would not open is tried again at
    /// the next record, and one that could not be moved aside is started over.
    fn append(&mut self, line: &[u8], record: Option<&LogRecord>) {
        let length = line.len() as u64;
        if self.file.is_none() {
            self.reopen();
        }
        if self.size > 0 && self.size + length > self.limit {
            if std::fs::rename(&self.path, rotated_path(&self.path)).is_err() {
                let _ = File::options().write(true).truncate(true).open(&self.path);
            }
            self.reopen();
            if self.size > 0 && self.size + length > self.limit {
                return;
            }
            let mut fields = BTreeMap::new();
            if let Some(run) = &self.running {
                fields.insert("serving_pid".to_string(), run.pid.to_string());
                fields.insert("last_record_at".to_string(), run.last.time.clone());
                fields.insert("last_event".to_string(), run.last.event.clone());
            } else {
                fields.insert("serving_pid".to_string(), String::new());
            }
            let continued = sink::line(&this_process(CONTINUED, fields));
            if let Some(file) = &mut self.file
                && file.write_all(continued.as_bytes()).is_ok()
            {
                self.size += continued.len() as u64;
            }
        }
        if let Some(file) = &mut self.file
            && file.write_all(line).is_ok()
        {
            self.size += length;
            if let Some(record) = record {
                self.observe(record);
            }
        }
    }

    fn observe(&mut self, record: &LogRecord) {
        let event = record.event.as_str();
        if matches!(event, STARTED | SERVING | RESUMED) {
            let last =
                LastRecord { time: format_iso8601(record.time_ms), event: record.event.clone() };
            self.running = Some(Running { pid: record.pid, last });
        } else if let Some(run) = &mut self.running
            && run.pid == record.pid
        {
            if matches!(event, STOPPED | FAILED) {
                self.running = None;
            } else {
                run.last.time = format_iso8601(record.time_ms);
                run.last.event.clone_from(&record.event);
            }
        }
    }
}

/// Opened close-on-exec, as std opens every file, so no pane's program inherits it.
fn append_to(path: &Path) -> std::io::Result<File> {
    File::options().create(true).append(true).mode(0o600).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path = std::env::temp_dir().join(format!("zeno-log-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn record(event: &str) -> LogRecord {
        LogRecord::now(LogLevel::Info, "daemon", 1, event, BTreeMap::new())
    }

    /// A log's text: each record the event `pid` logged.
    fn by(records: &[(i32, &str)]) -> String {
        let line = |&(pid, event): &(i32, &str)| {
            sink::line(&LogRecord::now(LogLevel::Info, "daemon", pid, event, BTreeMap::new()))
        };
        records.iter().map(line).collect()
    }

    /// A record of `plugin` at `level`, numbered by `n` so each line is told apart.
    fn about(plugin: &str, level: LogLevel, n: usize) -> String {
        let fields = BTreeMap::from([
            ("n".to_string(), n.to_string()),
            ("plugin".to_string(), plugin.to_string()),
        ]);
        sink::line(&LogRecord::now(level, "daemon", 1, format!("plugin.{plugin}.said"), fields))
    }

    #[test]
    fn a_plugins_records_are_read_from_both_files_oldest_first() {
        let scratch = Scratch::new("plugin-records");
        let path = scratch.0.join("daemon.log");
        let older = [
            about("tidy", LogLevel::Info, 1),
            about("other", LogLevel::Info, 2),
            "{\"plugin\":\"tidy\", not json\n".to_string(),
        ];
        std::fs::write(rotated_path(&path), older.concat()).unwrap();
        let newer = [
            about("tidy", LogLevel::Debug, 3),
            by(&[(1, "daemon.started")]),
            about("tidy", LogLevel::Warn, 4),
            about("tidy_two", LogLevel::Error, 5),
        ];
        std::fs::write(&path, newer.concat()).unwrap();
        let numbers = |records: Vec<String>| -> Vec<String> {
            let value = |line: &String| serde_json::from_str::<serde_json::Value>(line).unwrap();
            records.iter().map(|line| value(line)["n"].as_str().unwrap().to_string()).collect()
        };

        let read = |name, level, last| plugin_records(&path, name, level, last).unwrap();
        assert_eq!(numbers(read("tidy", None, 100)), ["1", "3", "4"]);
        assert_eq!(numbers(read("", None, 100)), ["1", "2", "3", "4", "5"]);
        assert_eq!(numbers(read("tidy", Some(LogLevel::Info), 100)), ["1", "4"]);
        assert_eq!(numbers(read("", None, 2)), ["4", "5"], "the newest");
        assert!(read("tidy", None, 0).is_empty());
        let none = plugin_records(&scratch.0.join("none.log"), "tidy", None, 100);
        assert_eq!(none, Ok(Vec::new()));

        // The log rotates after the file it was rotated to has been read: what was the log is
        // read all the same, and the new log's record after it.
        let rotate = || {
            std::fs::rename(&path, rotated_path(&path)).unwrap();
            std::fs::write(&path, about("tidy", LogLevel::Info, 6)).unwrap();
        };
        let mut rotated = Some(rotate);
        let rotating = plugin_records_reading(&path, "tidy", None, 100, || {
            if let Some(rotate) = rotated.take() {
                rotate();
            }
        });
        assert_eq!(numbers(rotating.unwrap()), ["3", "4", "6"]);
    }

    #[test]
    fn a_log_that_cannot_be_read_is_an_error_and_not_an_empty_one() {
        let scratch = Scratch::new("plugin-records-unreadable");
        let path = scratch.0.join("daemon.log");
        std::fs::create_dir(&path).unwrap();
        let read = plugin_records(&path, "tidy", None, 100);
        assert!(read.as_ref().is_err_and(|why| why.contains("could not be read")), "{read:?}");
    }

    /// A successor that fails to take over leaves its records, its `daemon.failed` among them,
    /// in the log of the daemon that goes on serving.
    #[test]
    fn a_failed_successors_ending_is_not_the_serving_daemons() {
        let log = by(&[
            (1, "daemon.started"),
            (2, "daemon.handoff.taking_over"),
            (2, "daemon.failed"),
            (1, "daemon.handoff.failed"),
            (1, "test.last"),
        ]);
        assert_eq!(unsaid(&log), "test.last");
    }

    /// A daemon that failed before it served says nothing of the one killed before it.
    #[test]
    fn a_start_that_failed_does_not_end_the_run_before_it() {
        let log = by(&[(1, "daemon.started"), (1, "test.last"), (3, "daemon.failed")]);
        assert_eq!(unsaid(&log), "test.last");
    }

    fn lines(events: &[&str]) -> String {
        events.iter().map(|event| sink::line(&record(event))).collect()
    }

    fn ending_in(log: &str) -> Option<Ending> {
        EndScan::default().read(log)
    }

    fn unended(socket: &Path) -> Option<LastRecord> {
        running_in_files(&path_for(socket)).map(|run| run.last)
    }

    fn unsaid(log: &str) -> String {
        match ending_in(log) {
            Some(Ending::Unsaid(run)) => run.last.event,
            other => panic!("expected a run that never said it ended, got {other:?}"),
        }
    }

    #[test]
    fn a_log_whose_last_run_wrote_no_ending_is_unended_and_names_its_last_record() {
        let killed = lines(&[STARTED, STOPPED, STARTED, "test.last"]);
        assert_eq!(unsaid(&killed), "test.last");
        assert_eq!(unsaid(&lines(&[STARTED])), STARTED);
        // A line cut short by the kill is no record.
        let torn = format!("{killed}{{\"time\":\"2026-11");
        assert_eq!(unsaid(&torn), "test.last");
    }

    #[test]
    fn a_log_whose_last_run_stopped_or_failed_is_ended() {
        assert_eq!(ending_in(&lines(&[STARTED, "test.work", STOPPED])), Some(Ending::Said));
        assert_eq!(ending_in(&lines(&[STARTED, FAILED])), Some(Ending::Said));
        assert_eq!(ending_in(""), None, "an empty file says nothing either way");
    }

    /// The daemon that took the panes over is the one whose ending counts, and the one that
    /// handed them over never says it stopped.
    #[test]
    fn after_a_handoff_the_successors_ending_is_the_one_read() {
        let handed = [(1, STARTED), (1, "daemon.handoff.committed"), (2, SERVING)];
        let stopped = by(&[&handed[..], &[(2, STOPPED)]].concat());
        assert_eq!(ending_in(&stopped), Some(Ending::Said));
        let killed = by(&[&handed[..], &[(2, "test.last")]].concat());
        assert_eq!(unsaid(&killed), "test.last");
    }

    /// A file the log was rotated into opens with whose run it continues, so a run older than
    /// both files still has its ending told apart. A file with no such record cannot say.
    #[test]
    fn a_run_rotated_past_its_start_is_read_from_the_record_its_file_opens_with() {
        assert_eq!(unsaid(&lines(&[CONTINUED, "test.last"])), "test.last");
        assert_eq!(ending_in(&lines(&[CONTINUED, "test.work", STOPPED])), Some(Ending::Said));
        assert_eq!(ending_in(&lines(&["test.first", "test.last"])), None);
        assert_eq!(ending_in(&lines(&["test.work", STOPPED])), None);
    }

    #[test]
    fn a_failed_start_can_rotate_the_log_without_hiding_the_previous_kill() {
        let scratch = Scratch::new("failed-start-rotated");
        let socket = scratch.0.join("daemon.sock");
        let path = path_for(&socket);
        let previous = by(&[(1, STARTED), (1, "test.last")]);
        std::fs::write(&path, &previous).unwrap();

        for _ in 0..3 {
            let failed = DaemonLog::new(Rotating::open(path.clone(), previous.len() as u64));
            failed.write(&this_process(FAILED, BTreeMap::new()));
            assert!(rotated_path(&path).exists());
            assert_eq!(unended(&socket).map(|last| last.event), Some("test.last".to_string()));
        }
        assert!(!std::fs::read_to_string(rotated_path(&path)).unwrap().contains(STARTED));
    }

    #[test]
    fn a_successor_that_rotates_the_log_and_dies_leaves_the_old_daemons_stop_readable() {
        let scratch = Scratch::new("rollback-rotated");
        let socket = scratch.0.join("daemon.sock");
        let path = path_for(&socket);
        let predecessor = DaemonLog::new(Rotating::open(path.clone(), 2000));
        predecessor.write(&record(STARTED));
        predecessor.withhold_file();
        let limit = std::fs::metadata(&path).unwrap().len();
        let successor = DaemonLog::new(Rotating::closed(path.clone(), limit));
        successor.withhold_file();
        successor.write(&this_process("daemon.handoff.taking_over", BTreeMap::new()));
        successor.write_file();
        drop(successor);

        assert!(rotated_path(&path).exists());
        assert_eq!(unended(&socket).map(|last| last.event), Some(STARTED.to_string()));
        predecessor.write_file();
        predecessor.write(&record(RESUMED));
        assert_eq!(unended(&socket).map(|last| last.event), Some(RESUMED.to_string()));
        predecessor.write_then(&record(STOPPED), true);
        assert_eq!(unended(&socket), None);
    }

    #[test]
    fn a_file_the_log_is_rotated_into_opens_by_saying_whose_run_it_continues() {
        let scratch = Scratch::new("continued");
        let path = scratch.0.join("daemon.log");
        let log = DaemonLog::new(Rotating::open(path.clone(), 2000));
        log.write(&record(STARTED));
        for index in 0..100 {
            log.write(&record(&format!("test.record.{index}")));
        }
        let current = std::fs::read_to_string(&path).unwrap();
        let first = current.lines().next().unwrap();
        assert!(first.contains(CONTINUED), "{first}");
        assert!(first.contains("\"serving_pid\":\"1\""), "{first}");
        assert!(matches!(ending_in(&current), Some(Ending::Unsaid(_))));
    }

    #[test]
    fn nothing_is_written_after_the_record_that_seals_the_log() {
        let scratch = Scratch::new("sealed");
        let path = scratch.0.join("daemon.log");
        let log = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        log.write_then(&record(STOPPED), true);
        log.write(&record("test.straggler"));
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(file.contains(STOPPED) && !file.contains("test.straggler"), "{file}");
    }

    #[test]
    fn the_rotated_file_answers_when_the_current_one_holds_no_record() {
        let scratch = Scratch::new("unended");
        let socket = scratch.0.join("daemon.sock");
        assert_eq!(unended(&socket), None, "no log at all");
        std::fs::write(scratch.0.join("daemon.log.1"), lines(&["daemon.started"])).unwrap();
        assert!(unended(&socket).is_some());
        std::fs::write(scratch.0.join("daemon.log"), lines(&["daemon.stopped"])).unwrap();
        assert_eq!(unended(&socket), None);
    }

    #[test]
    fn the_daemons_log_can_hold_more_than_four_mib() {
        let scratch = Scratch::new("log-budget");
        let path = scratch.0.join("daemon.log");
        let four_mib = 4 << 20;
        File::create(&path).unwrap().set_len(four_mib).unwrap();

        let log = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        log.write(&record("test.after_four_mib"));

        assert!(path.metadata().unwrap().len() > four_mib);
        assert!(!rotated_path(&path).exists());
    }

    #[test]
    fn the_file_is_rotated_before_it_passes_its_limit_and_keeps_the_newest_records() {
        let scratch = Scratch::new("rotate");
        let path = scratch.0.join("daemon.log");
        let log = DaemonLog::new(Rotating::open(path.clone(), 2000));
        for index in 0..100 {
            log.write(&record(&format!("test.record.{index}")));
        }
        let current = std::fs::read_to_string(&path).unwrap();
        let previous = std::fs::read_to_string(scratch.0.join("daemon.log.1")).unwrap();
        assert!(current.len() <= 2000 && previous.len() <= 2000);
        assert!(current.contains("test.record.99\""), "the newest record is in the file");
        assert!(!previous.contains("test.record.0\""), "the oldest is gone");
        assert!(current.lines().chain(previous.lines()).all(|line| line.ends_with('}')));
    }

    #[test]
    fn records_left_by_an_earlier_handoff_are_not_taken_in_by_a_later_one() {
        let scratch = Scratch::new("stale");
        let path = scratch.0.join("daemon.log");
        std::fs::write(handed_over_path(&path), "{\"event\":\"stale\"}\n").unwrap();
        let log = DaemonLog::new(Rotating::open(path.clone(), 2000));
        log.forget_handed_over();
        assert_eq!(log.take_in_handed_over(), 0);
    }

    #[test]
    fn a_file_that_cannot_be_moved_aside_is_started_over_rather_than_grown() {
        let scratch = Scratch::new("stuck");
        let path = scratch.0.join("daemon.log");
        // A directory with something in it, which no rename replaces.
        std::fs::create_dir_all(scratch.0.join("daemon.log.1/in-the-way")).unwrap();
        let log = DaemonLog::new(Rotating::open(path.clone(), 2000));
        for index in 0..100 {
            log.write(&record(&format!("test.record.{index}")));
        }
        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.len() <= 2000, "{} bytes past a 2000-byte limit", current.len());
        assert!(current.contains("test.record.99\""), "the newest record is in the file");
    }

    #[test]
    fn a_file_that_would_not_open_is_tried_again_at_the_next_record() {
        let scratch = Scratch::new("reopen");
        let path = scratch.0.join("later/daemon.log");
        let log = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        log.write(&record("test.record.lost"));
        std::fs::create_dir_all(scratch.0.join("later")).unwrap();
        log.write(&record("test.record.kept"));
        assert!(std::fs::read_to_string(&path).unwrap().contains("test.record.kept"));
    }

    #[test]
    fn a_follower_is_replayed_what_it_has_not_seen_of_the_last_records() {
        let scratch = Scratch::new("replay");
        let log = DaemonLog::new(Rotating::open(scratch.0.join("daemon.log"), FILE_BYTES));
        for index in 0..KEPT + 5 {
            log.write(&record(&format!("test.record.{index}")));
        }
        let inner = log.inner();
        assert_eq!(inner.span(), (6, (KEPT + 5) as u64), "the first five have left memory");
        let all = inner.replay(None);
        assert_eq!(all.len(), KEPT);
        assert!(all[0].1.contains("test.record.5\""));
        let later: Vec<u64> = inner.replay(Some(1000)).iter().map(|(number, _)| *number).collect();
        assert_eq!(later, vec![1001, 1002, 1003, 1004, 1005]);
    }

    /// Two daemons share the file across a handoff and never write it at once: the one handing
    /// over stops at its commit, the one taking over starts there, and each writes what it kept
    /// meanwhile when it takes the file back.
    #[test]
    fn records_withheld_from_the_file_reach_it_in_order_once_it_is_written_again() {
        let scratch = Scratch::new("withheld");
        let path = scratch.0.join("daemon.log");
        let log = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        log.write(&record("test.record.before"));
        log.withhold_file();
        log.write(&record("test.record.while"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("test.record.while"));
        log.write_file();
        log.write(&record("test.record.after"));
        let file = std::fs::read_to_string(&path).unwrap();
        let events: Vec<&str> = ["before", "while", "after"]
            .into_iter()
            .filter(|event| file.contains(&format!("test.record.{event}\"")))
            .collect();
        assert_eq!(events, ["before", "while", "after"]);
        let at = |event: &str| file.find(&format!("test.record.{event}\"")).unwrap();
        assert!(at("before") < at("while") && at("while") < at("after"));
    }

    #[test]
    fn seal_withheld_returns_post_commit_records_in_order_and_blocks_stragglers() {
        let scratch = Scratch::new("seal-withheld");
        let path = scratch.0.join("daemon.log");
        let old = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        old.write(&record("daemon.handoff.committed"));
        old.withhold_file();
        old.write(&record("daemon.handoff.perform_dropped"));
        old.write(&record("daemon.handoff.done"));
        let trailing = old.seal_withheld();
        old.write(&record("test.straggler"));
        assert_eq!(trailing.len(), 2);
        assert!(trailing[0].contains("daemon.handoff.perform_dropped"));
        assert!(trailing[1].contains("daemon.handoff.done"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("daemon.handoff.done"));

        let successor = DaemonLog::new(Rotating::open(path.clone(), FILE_BYTES));
        successor.write(&record(SERVING));
        successor.take_in_predecessor_log(&trailing, 1);
        let replayed: Vec<String> =
            successor.inner().replay(None).into_iter().map(|(_, line)| line.to_string()).collect();
        assert!(replayed.iter().any(|line| line.contains("daemon.handoff.perform_dropped")));
        assert!(replayed.iter().any(|line| line.contains("daemon.handoff.done")));
        assert!(replayed.iter().any(|line| {
            line.contains("daemon.handoff.predecessor_log")
                && line.contains("\"from_pid\":\"1\"")
                && line.contains("\"records\":\"2\"")
        }));
        successor.write_then(&record(STOPPED), true);
        successor.take_in_predecessor_log(&[r#"{"event":"late.after.seal"}"#.to_string()], 1);
        let file = std::fs::read_to_string(&path).unwrap();
        let at = |event: &str| file.find(event).unwrap();
        assert!(at("daemon.handoff.committed") < at(SERVING));
        assert!(at(SERVING) < at("daemon.handoff.perform_dropped"));
        assert!(at("daemon.handoff.perform_dropped") < at("daemon.handoff.done"));
        assert!(at("daemon.handoff.done") < at("daemon.handoff.predecessor_log"));
        assert!(!file.contains("test.straggler"));
        assert!(!file.contains("late.after.seal"));
    }

    #[test]
    fn after_a_handoff_old_daemons_trailing_records_do_not_hide_successors_ending() {
        let handed = [
            (1, STARTED),
            (1, "daemon.handoff.committed"),
            (2, SERVING),
            (1, "daemon.handoff.perform_dropped"),
            (1, "daemon.handoff.done"),
        ];
        let stopped = by(&[&handed[..], &[(2, STOPPED)]].concat());
        assert_eq!(ending_in(&stopped), Some(Ending::Said));
        let killed = by(&[&handed[..], &[(2, "test.last")]].concat());
        assert_eq!(unsaid(&killed), "test.last");
    }
}
