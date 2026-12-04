//! Authenticated OSC 7577 reports and the owning machine's resume policy.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use muster_core::config::{ResumeAction, ResumeRule, parse_resume_rules};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use crate::{process, pty};

pub(crate) const TOKEN_ENV: &str = "OSC7577_TOKEN";
const MAX_BODY_BYTES: usize = 2048;
const MAX_ARGUMENTS: usize = 64;
const WINDOW_SECONDS: u64 = 60;
const EXIT_GRACE_MS: u64 = 2_000;
const MAX_OWNERS: usize = 64;
const MAX_SAME_SECOND: usize = 32;
const MAX_HANDOFF_BYTES: usize = 320_000;

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Token(String);

impl Token {
    pub(crate) fn new() -> Option<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).ok()?;
        Some(Self(bytes.iter().map(|byte| format!("{byte:02x}")).collect()))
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
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Owner {
    pid: i32,
    started: u64,
}

impl Owner {
    pub(crate) fn of(pid: i32, session: i32, uid: u32) -> Option<Self> {
        let started = pty::process_started(pid)?;
        // SAFETY: getsid only queries the pid's session.
        if unsafe { libc::getsid(pid) } != session || process::uid_and_parent(pid)?.0 != uid {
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

#[derive(Debug, Serialize, Deserialize)]
struct Seen {
    owner: Owner,
    seconds: u64,
    macs: Vec<[u8; 32]>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Held {
    owner: Owner,
    record: Record,
    exited_ms: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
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
        if self.blocked {
            return false;
        }
        self.clock_seconds = self.clock_seconds.max(now_seconds);
        if !report.fresh(self.clock_seconds) {
            return false;
        }
        self.seen.retain(|seen| seen.seconds.saturating_add(WINDOW_SECONDS) >= self.clock_seconds);
        if let Some(seen) = self.seen.iter_mut().find(|seen| seen.owner == owner) {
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
            self.seen.push(Seen { owner, seconds: report.time_seconds, macs: vec![report.mac] });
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

    pub(crate) fn handoff(&self) -> Option<Vec<u8>> {
        self.token.as_ref()?;
        serde_json::to_vec(self).ok()
    }

    pub(crate) fn adopted(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_HANDOFF_BYTES {
            return None;
        }
        let live: Self = serde_json::from_slice(bytes).ok()?;
        if live
            .token
            .as_ref()
            .is_none_or(|token| token.0.len() != 64 || !token.0.bytes().all(is_hex))
            || live.seen.len() > MAX_OWNERS
            || live.seen.iter().any(|seen| seen.macs.len() > MAX_SAME_SECOND)
            || live.held.as_ref().is_some_and(|held| !held.record.valid())
        {
            return None;
        }
        Some(live)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Policy {
    config: Option<PathBuf>,
    pub(crate) home: PathBuf,
}

impl Policy {
    pub(crate) fn new(config: Option<PathBuf>, home: PathBuf) -> Self {
        Self { config, home }
    }

    fn rule(&self, record: &Record) -> Option<(ResumeRule, PathBuf)> {
        if !record.valid() || uid()? != record.uid {
            return None;
        }
        let config = std::fs::read_to_string(self.config.as_ref()?).ok()?;
        let cwd = record.cwd.canonicalize().ok()?;
        if !cwd.is_dir() {
            return None;
        }
        let rule = parse_resume_rules(&config).ok()?.into_iter().find(|rule| {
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

    pub(crate) fn launch_args(
        &self,
        record: &Record,
        daemon: &Path,
    ) -> Option<(PathBuf, Vec<String>)> {
        let (_, cwd, _) = self.authorize(record)?;
        let mut args = vec![
            daemon.to_str()?.to_owned(),
            "exec-resume".to_string(),
            self.config.as_ref()?.to_str()?.to_owned(),
            record.uid.to_string(),
            record.cwd.to_str()?.to_owned(),
        ];
        args.extend(record.argv.iter().cloned());
        Some((cwd, args))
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
    if execute(&mut args).is_none() {
        eprintln!("Muster could not resume the program under the current resume rules.");
    }
    ExitCode::FAILURE
}

fn execute(args: &mut impl Iterator<Item = OsString>) -> Option<()> {
    let config = PathBuf::from(args.next()?);
    let uid = args.next()?.to_str()?.parse().ok()?;
    let cwd = PathBuf::from(args.next()?);
    let argv = args.map(|arg| arg.into_string().ok()).collect::<Option<Vec<_>>>()?;
    let policy = Policy::new(Some(config), PathBuf::new());
    let record = Record { uid, cwd, argv };
    let (executable, cwd, arguments) = policy.authorize(&record)?;
    let name = &record.argv[0];
    if !Path::new(name).is_absolute()
        && find_on_path(name, &std::env::var_os("PATH")?)?.canonicalize().ok()? != executable
    {
        return None;
    }
    let error = Command::new(executable).arg0(name).args(arguments).current_dir(cwd).exec();
    eprintln!("Muster could not start the resume program ({:?}).", error.kind());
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
        let mut adopted = Live::adopted(&live.handoff().unwrap()).unwrap();
        for frame in [&first, &clear, &older] {
            assert!(!adopted.permit(owner, &Report::read(frame.as_bytes(), &token).unwrap(), 160));
        }
        assert!(!Report::read(first.as_bytes(), &token).unwrap().fresh(161));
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
}
