//! Authenticated OSC 7577 reports and the owning machine's resume policy.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::io::{self, Write as _};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use muster_core::config::{ResumeAction, ResumeRule, parse_resume_rules};
use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto::handoff::program_resume as wire;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use crate::clock;
use crate::{process, pty};

pub(crate) const TOKEN_ENV: &str = "OSC7577_TOKEN";
const MAX_BODY_BYTES: usize = 2048;
const MAX_ARGUMENTS: usize = 64;
const WINDOW_SECONDS: u64 = 60;
const EXIT_GRACE_MS: u64 = 2_000;
const MAX_OWNERS: usize = 64;
const MAX_SAME_SECOND: usize = 32;
const MAX_HANDOFF_BYTES: usize = 320_000;
const MAX_LAUNCH_BYTES: u32 = 32_000;
const PATH_PATIENCE: Duration = Duration::from_secs(2);
const FIRST_LAUNCH_FD: i32 = 64;

#[derive(Clone)]
pub(crate) struct Token(String);

impl Token {
    pub(crate) fn new() -> Option<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).ok()?;
        let alphabet = b"0123456789abcdef";
        let mut encoded = String::with_capacity(64);
        for byte in bytes {
            encoded.push(char::from(alphabet[usize::from(byte >> 4)]));
            encoded.push(char::from(alphabet[usize::from(byte & 0xf)]));
        }
        Some(Self(encoded))
    }

    pub(crate) fn environment(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Token(..)")
    }
}

fn is_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn unhex(byte: u8) -> u8 {
    if byte.is_ascii_digit() { byte - b'0' } else { byte - b'a' + 10 }
}

fn authenticated<'a>(body: &'a [u8], token: &Token) -> Option<(&'a str, [u8; 32])> {
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let (text, mac) = std::str::from_utf8(body).ok()?.rsplit_once(":mac=")?;
    if mac.len() != 64 || !mac.bytes().all(is_hex) {
        return None;
    }
    let mut received = [0; 32];
    for (byte, pair) in received.iter_mut().zip(mac.as_bytes().chunks_exact(2)) {
        *byte = (unhex(pair[0]) << 4) | unhex(pair[1]);
    }
    // Not an HMAC, deliberately: the OSC 7577 spec defines the mac as SHA-256 over the body, a
    // colon and the token, so that a shell script can compute it by piping the token into
    // `sha256sum` and never put it on a command line. A program following the spec signs this
    // way, and the test vector from the spec's "Valid reports" section pins it below
    // (https://www.superlogical.com/rex/docs/build/program-resume#mac).
    let mut hash = Sha256::new();
    hash.update(text.as_bytes());
    hash.update(b":");
    hash.update(token.0.as_bytes());
    let expected: [u8; 32] = hash.finalize().into();
    bool::from(expected.ct_eq(&received)).then_some((text, received))
}

pub(crate) struct Report<'a> {
    pub(crate) pid: i32,
    time_seconds: u64,
    mac: [u8; 32],
    text: &'a str,
}

impl Report<'_> {
    pub(crate) fn fresh(&self, now_seconds: u64) -> bool {
        self.time_seconds.abs_diff(now_seconds) <= WINDOW_SECONDS
    }

    pub(crate) fn read<'a>(body: &'a [u8], token: &Token) -> Option<Report<'a>> {
        let (text, mac) = authenticated(body, token)?;
        let field = |key| {
            let mut values = text.split(':').filter_map(|part| {
                let (name, value) = part.split_once('=')?;
                (name == key).then_some(value)
            });
            let value = values.next()?;
            (!value.starts_with('0')
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && values.next().is_none())
            .then_some(value)
        };
        let pid = field("pid")?.parse().ok()?;
        let time_seconds = field("time")?.parse().ok()?;
        Some(Report { pid, time_seconds, mac, text })
    }

    pub(crate) fn record(&self, token: &Token, home: &Path, uid: u32) -> Option<Record> {
        let mut pairs = BTreeMap::new();
        for pair in self.text.split(':') {
            let (key, value) = pair.split_once('=')?;
            if key.is_empty()
                || !key.bytes().all(|byte| byte.is_ascii_lowercase())
                || key == "mac"
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte))
                || pairs.insert(key, value).is_some()
            {
                return None;
            }
        }
        if let Some(need) = pairs.get("need")
            && !need.split(',').all(|key| {
                matches!(key, "pid" | "time" | "mac" | "argv" | "cwd" | "need" | "clear")
            })
        {
            return None;
        }
        // Both a clear and a rejected update remove this owner's record.
        if pairs.contains_key("clear") {
            return None;
        }
        let argv = pairs.get("argv")?.split(',').map(decode).collect::<Option<Vec<_>>>()?;
        let cwd = if let Some(encoded) = pairs.get("cwd") {
            let path = PathBuf::from(decode(encoded)?);
            if !path.is_absolute() {
                return None;
            }
            path
        } else {
            process::cwd(self.pid)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.to_owned())
        };
        if argv.iter().any(|argument| argument.contains(&token.0))
            || cwd
                .as_os_str()
                .as_encoded_bytes()
                .windows(token.0.len())
                .any(|part| part == token.0.as_bytes())
        {
            return None;
        }
        let record = Record { argv, cwd, uid };
        record.valid().then_some(record)
    }
}

fn decode(part: &str) -> Option<String> {
    let encoding = if part.ends_with('=') { STANDARD } else { STANDARD_NO_PAD };
    let text = String::from_utf8(encoding.decode(part).ok()?).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

pub(crate) fn now_seconds() -> u64 {
    clock::machine_wall().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Record {
    argv: Vec<String>,
    cwd: PathBuf,
    uid: u32,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Record(..)")
    }
}

impl Record {
    pub(crate) fn valid(&self) -> bool {
        self.cwd.is_absolute()
            && self.cwd.to_str().is_some_and(|cwd| !cwd.chars().any(char::is_control))
            && self.argv.len() <= MAX_ARGUMENTS
            && self.argv.iter().map(String::len).sum::<usize>() <= MAX_BODY_BYTES
            && self.argv.iter().all(|argument| !argument.chars().any(char::is_control))
            && self.argv.first().is_some_and(|command| {
                Path::new(command).is_absolute()
                    || (!command.is_empty()
                        && !command.contains('/')
                        && !command.starts_with('-')
                        && command != "."
                        && command != "..")
            })
    }

    fn carried(&self) -> wire::Record {
        wire::Record {
            argv: self.argv.clone(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            uid: self.uid,
        }
    }

    fn from_carried(carried: &wire::Record) -> Option<Self> {
        let record =
            Self { argv: carried.argv.clone(), cwd: PathBuf::from(&carried.cwd), uid: carried.uid };
        record.valid().then_some(record)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Owner {
    pid: i32,
    started: u64,
}

impl Owner {
    pub(crate) fn of(pid: i32, session: i32, uid: u32) -> Option<Self> {
        let started = pty::process_started(pid)?;
        if pty::process_session(pid)? != session || process::uid_and_parent(pid)?.0 != uid {
            return None;
        }
        (pty::process_started(pid) == Some(started)).then_some(Self { pid, started })
    }

    fn alive(self) -> bool {
        pty::process_started(self.pid) == Some(self.started)
    }

    pub(crate) fn descends_from(self, ancestor: Self) -> bool {
        let mut pid = self.pid;
        for _ in 0..32 {
            let Some((_, parent)) = process::uid_and_parent(pid) else { return false };
            if parent <= 1 || parent == pid {
                return false;
            }
            if parent == ancestor.pid {
                return ancestor.alive();
            }
            pid = parent;
        }
        false
    }
}

#[derive(Debug)]
struct Seen {
    pid: i32,
    seconds: u64,
    macs: Vec<[u8; 32]>,
}

#[derive(Debug)]
struct Held {
    owner: Owner,
    record: Record,
    exited_ms: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Live {
    pub(crate) token: Option<Token>,
    held: Option<Held>,
    seen: Vec<Seen>,
    clock_seconds: u64,
    blocked: bool,
}

impl Live {
    pub(crate) fn new(token: Option<Token>) -> Self {
        Self { token, ..Self::default() }
    }

    pub(crate) fn permit(&mut self, owner: Owner, report: &Report<'_>, now_seconds: u64) -> bool {
        self.clock_seconds = self.clock_seconds.max(now_seconds);
        if !report.fresh(self.clock_seconds) {
            return false;
        }
        self.seen.retain(|seen| seen.seconds.saturating_add(WINDOW_SECONDS) >= self.clock_seconds);
        if let Some(seen) = self.seen.iter_mut().find(|seen| seen.pid == owner.pid) {
            if seen.seconds > report.time_seconds {
                return false;
            }
            if seen.seconds < report.time_seconds {
                seen.seconds = report.time_seconds;
                seen.macs.clear();
            }
            if seen.macs.len() == MAX_SAME_SECOND || seen.macs.contains(&report.mac) {
                return false;
            }
            seen.macs.push(report.mac);
        } else {
            if self.seen.len() == MAX_OWNERS {
                return false;
            }
            self.seen.push(Seen {
                pid: owner.pid,
                seconds: report.time_seconds,
                macs: vec![report.mac],
            });
        }
        true
    }

    pub(crate) fn owner(&self) -> Option<Owner> {
        self.held.as_ref().map(|held| held.owner)
    }

    pub(crate) fn register(&mut self, owner: Owner, record: Option<Record>) -> bool {
        if self.blocked {
            return false;
        }
        if let Some(record) = record {
            self.held = Some(Held { owner, record, exited_ms: None });
            true
        } else if self.owner() == Some(owner) {
            self.held.take().is_some()
        } else {
            false
        }
    }

    pub(crate) fn launched(&mut self, owner: Owner, record: Record) -> bool {
        if self.held.is_some() || self.seen.iter().any(|seen| seen.pid == owner.pid) {
            return false;
        }
        self.register(owner, Some(record))
    }

    pub(crate) fn harness(&mut self, takes_precedence: bool) -> bool {
        self.blocked = takes_precedence;
        takes_precedence && self.held.take().is_some()
    }

    pub(crate) fn record(&self, reopening: bool) -> Option<Record> {
        self.held
            .as_ref()
            .filter(|held| !reopening || (held.exited_ms.is_none() && held.owner.alive()))
            .map(|held| held.record.clone())
    }

    pub(crate) fn check_owner(&mut self, now_ms: u64) -> bool {
        let Some(held) = &mut self.held else { return false };
        if held.exited_ms.is_none() && held.owner.alive() {
            return false;
        }
        if now_ms.saturating_sub(*held.exited_ms.get_or_insert(now_ms)) < EXIT_GRACE_MS {
            return false;
        }
        self.held.take().is_some()
    }

    pub(crate) fn handoff(&self) -> Option<wire::Live> {
        Some(wire::Live {
            token: self.token.as_ref()?.0.clone(),
            held: self.held.as_ref().map(|held| wire::Held {
                pid: held.owner.pid,
                process_start_stamp: held.owner.started,
                record: Some(held.record.carried()),
                exited_ms: held.exited_ms,
            }),
            seen: self
                .seen
                .iter()
                .map(|seen| wire::Seen {
                    pid: seen.pid,
                    time_seconds: seen.seconds,
                    macs: seen.macs.iter().map(|mac| mac.to_vec()).collect(),
                })
                .collect(),
            clock_seconds: self.clock_seconds,
            blocked: self.blocked,
        })
    }

    pub(crate) fn adopted(carried: &wire::Live) -> Option<Self> {
        if carried.encoded_len() > MAX_HANDOFF_BYTES
            || carried.token.len() != 64
            || !carried.token.bytes().all(is_hex)
            || carried.seen.len() > MAX_OWNERS
            || carried.seen.iter().any(|seen| seen.macs.len() > MAX_SAME_SECOND)
        {
            return None;
        }
        let held = match &carried.held {
            Some(held) => Some(Held {
                owner: Owner { pid: held.pid, started: held.process_start_stamp },
                record: Record::from_carried(held.record.as_ref()?)?,
                exited_ms: held.exited_ms,
            }),
            None => None,
        };
        let seen = carried
            .seen
            .iter()
            .map(|seen| {
                Some(Seen {
                    pid: seen.pid,
                    seconds: seen.time_seconds,
                    macs: seen
                        .macs
                        .iter()
                        .map(|mac| mac.as_slice().try_into().ok())
                        .collect::<Option<_>>()?,
                })
            })
            .collect::<Option<_>>()?;
        Some(Self {
            token: Some(Token(carried.token.clone())),
            held,
            seen,
            clock_seconds: carried.clock_seconds,
            blocked: carried.blocked,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Policy {
    config: Option<PathBuf>,
    pub(crate) home: PathBuf,
}

impl Policy {
    pub(crate) fn new(config: Option<PathBuf>, home: PathBuf) -> Self {
        Self { config: config.and_then(|path| std::path::absolute(path).ok()), home }
    }

    /// Validates `resume.toml` when present so a malformed file warns immediately on startup.
    pub(crate) fn validate(&self) {
        let _ = self.load_rules();
    }

    fn load_rules(&self) -> Option<Vec<ResumeRule>> {
        let path = self.config.as_ref()?;
        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(path).is_err() =>
            {
                return None;
            }
            Err(error) => {
                log::warn(
                    "daemon.program_resume.invalid_rules",
                    fields! {
                        "path" => path.display().to_string(),
                        "error" => error,
                        "impact" => "every OSC 7577 resume is denied until the file can be read",
                        "check" => "whether resume.toml is readable by this daemon",
                    },
                );
                return None;
            }
        };
        match parse_resume_rules(&source) {
            Ok(rules) => Some(rules),
            Err(error) => {
                log::warn(
                    "daemon.program_resume.invalid_rules",
                    fields! {
                        "path" => path.display().to_string(),
                        "error" => error,
                        "impact" => "every OSC 7577 resume is denied until resume.toml is valid",
                        "check" => "fix the syntax or rule fields in resume.toml",
                    },
                );
                None
            }
        }
    }

    fn rule(&self, record: &Record) -> Option<(ResumeRule, PathBuf)> {
        if !record.valid() || uid()? != record.uid {
            return None;
        }
        let rules = self.load_rules()?;
        let cwd = record.cwd.canonicalize().ok()?;
        if !cwd.is_dir() {
            return None;
        }
        let rule = rules.into_iter().find(|rule| {
            rule.command == record.argv[0]
                && rule.directory.canonicalize().is_ok_and(|directory| cwd.starts_with(directory))
        })?;
        Some((rule, cwd))
    }

    fn authorize(&self, record: &Record) -> Option<(PathBuf, PathBuf, Vec<String>)> {
        let (rule, cwd) = self.rule(record)?;
        let executable = rule.executable.canonicalize().ok()?;
        if !executable.is_file()
            || (Path::new(&rule.command).is_absolute()
                && Path::new(&rule.command).canonicalize().ok()? != executable)
        {
            return None;
        }
        let arguments = filter_args(&rule, &record.argv[1..])?;
        Some((executable, cwd, arguments))
    }

    pub(crate) fn permits(&self, record: &Record) -> bool {
        self.authorize(record).is_some()
    }

    fn authorize_launch(
        &self,
        record: &Record,
        shell_path: Option<OsString>,
    ) -> Option<(PathBuf, PathBuf, Vec<String>)> {
        let policy = self.clone();
        let record = record.clone();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("resume policy".to_string())
            .spawn(move || {
                let authorized = policy.authorize(&record).filter(|(executable, _, _)| {
                    let command = &record.argv[0];
                    Path::new(command).is_absolute()
                        || shell_path.is_none_or(|path| {
                            find_on_path(command, &path)
                                .and_then(|found| found.canonicalize().ok())
                                .as_ref()
                                == Some(executable)
                        })
                });
                let _ = send.send(authorized);
            })
            .ok()?;
        receive.recv_timeout(PATH_PATIENCE).ok().flatten()
    }

    pub(crate) fn restore_directories<'a>(
        &self,
        records: impl Iterator<Item = (&'a str, &'a Record)>,
    ) -> HashMap<String, PathBuf> {
        let (send, receive) = std::sync::mpsc::channel();
        let deadline = clock::machine_now() + PATH_PATIENCE;
        for (name, record) in records {
            let (name, record, policy, send) =
                (name.to_owned(), record.clone(), self.clone(), send.clone());
            let _ = std::thread::Builder::new().name("restore resume policy".to_string()).spawn(
                move || {
                    if let Some((_, cwd, _)) = policy.authorize(&record) {
                        let _ = send.send((name, cwd));
                    }
                },
            );
        }
        drop(send);
        let mut directories = HashMap::new();
        while let Ok((name, cwd)) =
            receive.recv_timeout(deadline.saturating_duration_since(clock::machine_now()))
        {
            directories.insert(name, cwd);
        }
        directories
    }

    pub(crate) fn prepare(
        &self,
        record: &Record,
        prechecked_cwd: Option<&Path>,
    ) -> Option<(PathBuf, OwnedFd, Pending)> {
        let cwd = if let Some(cwd) = prechecked_cwd {
            cwd.to_path_buf()
        } else {
            let (_, cwd, _) = self.authorize_launch(record, None)?;
            cwd
        };
        let launch = LaunchData { config: self.config.clone()?, record: record.clone() };
        let bytes = serde_json::to_vec(&launch).ok()?;
        let (mut parent, child) = UnixStream::pair().ok()?;
        // Interactive login Bash uses and closes some low descriptors during startup.
        // Keep the launch channel above that range without reserving a fixed descriptor.
        // SAFETY: fcntl duplicates an open descriptor owned by the socket.
        let inherited =
            unsafe { libc::fcntl(child.as_raw_fd(), libc::F_DUPFD_CLOEXEC, FIRST_LAUNCH_FD) };
        if inherited < 0 {
            return None;
        }
        // SAFETY: successful fcntl returned a new, open descriptor owned by this process.
        let inherited = unsafe { OwnedFd::from_raw_fd(inherited) };
        parent.set_write_timeout(Some(Duration::from_millis(50))).ok()?;
        muster_frame::write_frame(&mut parent, &bytes).ok()?;
        parent.set_nonblocking(true).ok()?;
        let pending = Pending { link: parent, record: record.clone() };
        Some((cwd, inherited, pending))
    }
}

#[derive(Serialize, Deserialize)]
struct LaunchData {
    config: PathBuf,
    record: Record,
}

#[derive(Debug)]
pub(crate) struct Pending {
    link: UnixStream,
    record: Record,
}

impl Pending {
    pub(crate) fn received_pid(&self) -> io::Result<i32> {
        let mut bytes = [0; 4];
        // Both daemons hold the same receive queue during replacement. Leave the reply
        // there until this end is closed so the predecessor can still see it on rollback.
        // SAFETY: recv only writes into the given four-byte buffer. The socket is nonblocking.
        let read = unsafe {
            libc::recv(
                self.link.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_PEEK,
            )
        };
        match read {
            4 => Ok(i32::from_be_bytes(bytes)),
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            -1 => Err(io::Error::last_os_error()),
            _ => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    pub(crate) fn record(self) -> Record {
        self.record
    }

    pub(crate) fn carry(&self) -> (wire::Record, BorrowedFd<'_>) {
        (self.record.carried(), self.link.as_fd())
    }

    pub(crate) fn adopt(carried: &wire::Record, link: OwnedFd) -> Option<Self> {
        let record = Record::from_carried(carried)?;
        Some(Self { link: UnixStream::from(link), record })
    }
}

pub(crate) fn uid() -> Option<u32> {
    // SAFETY: these functions only read this process's ids.
    let (real, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
    (real == effective && effective != 0).then_some(effective)
}

fn filter_args(rule: &ResumeRule, args: &[String]) -> Option<Vec<String>> {
    let mut kept = Vec::new();
    let mut arguments = args.iter();
    while let Some(argument) = arguments.next() {
        let (name, attached) = argument
            .split_once('=')
            .map_or((argument.as_str(), None), |(name, value)| (name, Some(value)));
        let flag = rule.flags.get(name)?;
        if flag.action == ResumeAction::Refuse {
            return None;
        }
        let split = match (flag.value, attached) {
            (true, Some(_)) if name.starts_with("--") => None,
            (false, None) => None,
            (true, None) => Some(arguments.next().filter(|value| !value.starts_with('-'))?),
            _ => return None,
        };
        if flag.action == ResumeAction::Keep {
            kept.push(argument.clone());
            kept.extend(split.cloned());
        }
    }
    Some(kept)
}

fn find_on_path(command: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).filter(|directory| directory.is_absolute()).find_map(|directory| {
        let candidate = directory.join(command);
        let stat = candidate.metadata().ok()?;
        (stat.is_file() && stat.permissions().mode() & 0o111 != 0).then_some(candidate)
    })
}

pub(crate) fn exec(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    execute(&mut args).unwrap_or_else(|reason| {
        eprintln!("Muster could not resume the program. {reason}");
        ExitCode::FAILURE
    })
}

pub(crate) fn shell(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    if let Some(fd) = args.next().and_then(|arg| arg.to_str()?.parse::<i32>().ok())
        && fd > 2
    {
        // SAFETY: fcntl only changes the flag on an inherited descriptor if it is still open.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    if let Some(shell) = args.next() {
        let error = Command::new(shell).args(args).exec();
        eprintln!("Muster could not return to the pane's shell ({:?}).", error.kind());
    }
    ExitCode::FAILURE
}

fn execute(parameters: &mut impl Iterator<Item = OsString>) -> Result<ExitCode, &'static str> {
    let fd: i32 = parameters
        .next()
        .and_then(|arg| arg.to_str()?.parse().ok())
        .ok_or("The shell did not pass the launch descriptor.")?;
    // SAFETY: this is a new helper process. It owns its inherited open descriptors.
    if fd <= 2 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err("The launch descriptor is closed.");
    }
    // SAFETY: the successful fcntl established that fd is open in this process.
    let mut link = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let bytes = muster_frame::read_frame(&mut link, MAX_LAUNCH_BYTES)
        .map_err(|_| "The launch channel did not supply a complete record.")?;
    let LaunchData { config, record } =
        serde_json::from_slice(&bytes).map_err(|_| "The launch record is invalid.")?;
    if !config.is_absolute() {
        return Err("The resume rules path is invalid.");
    }
    let policy = Policy::new(Some(config), PathBuf::new());
    let name = record.argv.first().ok_or("The launch record names no program.")?;
    let shell_path = if Path::new(name).is_absolute() {
        None
    } else {
        Some(std::env::var_os("PATH").ok_or("The launch shell supplied no PATH.")?)
    };
    let (executable, cwd, arguments) = policy
        .authorize_launch(&record, shell_path)
        .ok_or("The current resume rules, directory or executable did not pass validation.")?;
    let mut launch = Command::new(executable);
    launch.arg0(name).args(arguments).current_dir(cwd);
    wait_through_interrupts(&mut launch)
        .ok_or("The launch helper could not configure job signals.")?;
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!("Muster could not start the resume program ({:?}).", error.kind());
            return Ok(ExitCode::FAILURE);
        }
    };
    let pid = child.id().cast_signed();
    let _ = link.write_all(&pid.to_be_bytes());
    let _ = link.shutdown(std::net::Shutdown::Both);
    drop(link);
    let status = child.wait().map_err(|_| "The helper could not wait for the program.")?;
    let code = status.code().or_else(|| status.signal().map(|signal| 128 + signal));
    Ok(code.and_then(|code| u8::try_from(code).ok()).map_or(ExitCode::FAILURE, ExitCode::from))
}

fn wait_through_interrupts(launch: &mut Command) -> Option<()> {
    // The helper waits in the same foreground group as the program. If it died on Ctrl-C,
    // the shell would take back the terminal even when the program handled the interrupt.
    const SIGNALS: [i32; 2] = [libc::SIGINT, libc::SIGQUIT];
    // SAFETY: only this short-lived helper changes its signal dispositions. The child's
    // pre-exec closure restores defaults with async-signal-safe calls and no allocations.
    unsafe {
        for signal in SIGNALS {
            if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                return None;
            }
        }
        launch.pre_exec(|| {
            for signal in SIGNALS {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_the_published_mac_and_ignores_unsigned_changes() {
        let token = Token("dummy-token-replace-me".into());
        let signed = b"pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        let report = Report::read(signed, &token).unwrap();
        assert_eq!(report.pid, 74877);
        assert!(Report::read(signed, &Token("another-token".into())).is_none());
        assert!(Report::read(&signed[..signed.len() - 1], &token).is_none());
    }

    fn signed(body: &str, token: &Token) -> String {
        let mut hash = Sha256::new();
        hash.update(body.as_bytes());
        hash.update(b":");
        hash.update(token.environment().as_bytes());
        format!("{body}:mac={:x}", hash.finalize())
    }

    #[test]
    fn replay_watermarks_survive_handoff_and_allow_distinct_same_second_reports() {
        let token = Token::new().unwrap();
        let first = signed("pid=10:time=100:argv=cGk=", &token);
        let clear = signed("pid=10:time=100:clear=1", &token);
        let older = signed("pid=10:time=99:clear=1", &token);
        let mut live = Live::new(Some(token.clone()));
        let owner = Owner { pid: 10, started: 1 };
        for frame in [&first, &clear] {
            assert!(live.permit(owner, &Report::read(frame.as_bytes(), &token).unwrap(), 160));
        }
        let bytes = live.handoff().unwrap().encode_to_vec();
        let mut adopted = Live::adopted(&wire::Live::decode(bytes.as_slice()).unwrap()).unwrap();
        for frame in [&first, &clear, &older] {
            assert!(!adopted.permit(owner, &Report::read(frame.as_bytes(), &token).unwrap(), 160));
        }
        let reused = Owner { pid: owner.pid, started: owner.started + 1 };
        assert!(!adopted.permit(reused, &Report::read(first.as_bytes(), &token).unwrap(), 160));
        assert!(!Report::read(first.as_bytes(), &token).unwrap().fresh(161));
    }

    #[test]
    fn a_carried_replay_guard_refuses_a_mac_of_the_wrong_size() {
        let live = Live::new(Token::new());
        let mut carried = live.handoff().unwrap();
        carried.seen.push(wire::Seen { pid: 10, time_seconds: 100, macs: vec![vec![0; 31]] });
        assert!(Live::adopted(&carried).is_none());
    }

    #[test]
    fn arguments_reject_invalid_padding_and_control_bytes() {
        assert_eq!(decode("cGk="), Some("pi".to_string()));
        assert_eq!(decode("cGk"), Some("pi".to_string()));
        for malformed in ["cGk==", "cA=", "AA==", "wp8=", "//8="] {
            assert_eq!(decode(malformed), None);
        }
    }

    #[test]
    fn membership_is_checked_against_the_kernel_session_and_user() {
        let pid = i32::try_from(std::process::id()).unwrap();
        // SAFETY: these calls query the test process's own session and uid.
        let (session, uid) = unsafe { (libc::getsid(pid), libc::geteuid()) };
        assert!(Owner::of(pid, session, uid).is_some());
        assert!(Owner::of(pid, session + 1, uid).is_none());
        assert!(Owner::of(pid, session, uid.wrapping_add(1)).is_none());
    }

    #[test]
    fn the_policy_path_is_anchored_before_the_shell_changes_directory() {
        let policy =
            Policy::new(Some("relative-home/resume.toml".into()), "/another-directory".into());
        assert_eq!(
            policy.config.unwrap(),
            std::env::current_dir().unwrap().join("relative-home/resume.toml")
        );
    }

    #[test]
    fn a_predecessor_can_read_the_launch_reply_after_the_successor_abandons_it() {
        let (parent, mut helper) = UnixStream::pair().unwrap();
        parent.set_nonblocking(true).unwrap();
        let pending = Pending {
            link: parent,
            record: Record { argv: vec!["pi".into()], cwd: "/tmp".into(), uid: 1 },
        };
        let (record, fd) = pending.carry();
        let encoded = record.encode_to_vec();
        let carried = wire::Record::decode(encoded.as_slice()).unwrap();
        let invalid = wire::Record { cwd: "relative/directory".into(), ..carried.clone() };
        assert!(Pending::adopt(&invalid, fd.try_clone_to_owned().unwrap()).is_none());
        let successor = Pending::adopt(&carried, fd.try_clone_to_owned().unwrap()).unwrap();
        helper.write_all(&17_i32.to_be_bytes()).unwrap();
        assert_eq!(successor.received_pid().unwrap(), 17);
        drop(successor);
        assert_eq!(pending.received_pid().unwrap(), 17);
    }
}
