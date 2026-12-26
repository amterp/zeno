//! One directory of telemetry files: one per writer per UTC month.

use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use flexid::{OsRandom, RandomSource};
use serde::{Deserialize, Serialize};

use super::event::Envelope;
use crate::diagnostics::clock::civil_from_days;

/// The longest line written, its newline included. Several processes append to one file, and a
/// line this short goes in with one `write`, so no two are mixed.
pub const MAXIMUM_LINE_BYTES: usize = 4096;

/// The empty file that says recording is off, so that a program with no other way to be told
/// finds out with one `stat`.
pub const DISABLED: &str = "disabled";

const DAY_MS: u64 = 86_400_000;
const MB: u64 = 1_000_000;

/// Which program writes a file. Each has files of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Daemon,
    Cli,
    App,
}

impl Role {
    const ALL: [Role; 3] = [Role::Daemon, Role::Cli, Role::App];

    fn as_str(self) -> &'static str {
        match self {
            Role::Daemon => "daemon",
            Role::Cli => "cli",
            Role::App => "app",
        }
    }
}

/// The first line of every file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub header: u8,
    /// Random, so that a file deleted and begun again is never taken for the one before it.
    pub file_id: String,
    pub role: Role,
}

impl Header {
    /// None when `line` is not a header, or is cut short.
    pub(super) fn of_line(line: &[u8]) -> Option<Header> {
        line.ends_with(b"\n").then(|| serde_json::from_slice(line).ok())?
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Month {
    year: i64,
    month: i64,
}

impl Month {
    pub(super) fn of(ts_ms: u64) -> Month {
        let days = i64::try_from(ts_ms / DAY_MS).unwrap_or(i64::MAX / 2);
        let (year, month, _) = civil_from_days(days);
        Month { year, month }
    }

    fn file_name(self, role: Role) -> String {
        format!("{}-{:04}-{:02}.jsonl", role.as_str(), self.year, self.month)
    }

    /// What a file this module names holds, and none for any other file.
    pub(super) fn of_file(name: &str) -> Option<(Role, Month)> {
        Role::ALL.into_iter().find_map(|role| {
            let spelled = name.strip_prefix(role.as_str())?.strip_prefix('-')?;
            let (year, month) = spelled.strip_suffix(".jsonl")?.split_once('-')?;
            let month = Month { year: year.parse().ok()?, month: month.parse().ok()? };
            ((1..=12).contains(&month.month) && month.file_name(role) == name)
                .then_some((role, month))
        })
    }
}

/// One month of one program's records.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Held {
    month: Month,
    pub path: PathBuf,
    pub role: Role,
    pub bytes: u64,
}

impl Held {
    /// Whether every event in it is older than `ts_ms`.
    pub fn ended_before(&self, ts_ms: u64) -> bool {
        self.month < Month::of(ts_ms)
    }

    pub fn name(&self) -> String {
        self.month.file_name(self.role)
    }
}

/// The records in a directory, the oldest month first. None in one that does not exist.
pub fn held(directory: &Path) -> io::Result<Vec<Held>> {
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut held = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some((role, month)) = entry.file_name().to_str().and_then(Month::of_file) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            metadata => metadata?,
        };
        if metadata.is_file() {
            held.push(Held { month, path: entry.path(), role, bytes: metadata.len() });
        }
    }
    held.sort();
    Ok(held)
}

/// Deletes the months that ended before `ts_ms`, or every one when there is none, and says which
/// went.
pub fn delete_before(directory: &Path, ts_ms: Option<u64>) -> io::Result<Vec<Held>> {
    let mut old = held(directory)?;
    old.retain(|file| ts_ms.is_none_or(|ts_ms| file.ended_before(ts_ms)));
    if !old.is_empty() && !fs::symlink_metadata(directory)?.is_dir() {
        return Err(io::Error::new(ErrorKind::PermissionDenied, "it is a link to a directory"));
    }
    for file in &old {
        delete(&file.path)?;
    }
    Ok(old)
}

/// Deletes a file that another program may be deleting too.
fn delete(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Where one program writes.
#[derive(Debug, Clone)]
pub struct Files {
    directory: PathBuf,
    role: Role,
}

impl Files {
    pub fn new(directory: &Path, role: Role) -> Files {
        Files { directory: directory.to_path_buf(), role }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Appends one line to the file of the month it is dated, which is begun if it is missing.
    pub fn append(&self, envelope: &Envelope) -> io::Result<()> {
        let mut line = serde_json::to_vec(envelope)?;
        line.push(b'\n');
        if line.len() > MAXIMUM_LINE_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("the event is {} bytes, over {MAXIMUM_LINE_BYTES}", line.len()),
            ));
        }
        prepare_directory(&self.directory)?;
        let mut file = self.open(Month::of(envelope.ts_ms))?;
        if ends_mid_line(&file)? {
            line.insert(0, b'\n');
        }
        // One `write` rather than `write_all`, whose second call another writer could get ahead
        // of.
        let written = file.write(&line)?;
        if written == line.len() {
            Ok(())
        } else {
            Err(io::Error::new(ErrorKind::WriteZero, "the disk took only part of the line"))
        }
    }

    fn open(&self, month: Month) -> io::Result<File> {
        let path = self.directory.join(month.file_name(self.role));
        match open_to_append(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.begin(&path)?;
                open_to_append(&path)
            }
            opened => opened,
        }
    }

    /// Begins a file with its header already in it. Two programs can do this at once, so each
    /// writes a file of its own and links it into place, and whichever is second uses the first's.
    fn begin(&self, path: &Path) -> io::Result<()> {
        let file_id = random_hex()?;
        let temporary = self.directory.join(format!(".new-{file_id}"));
        let header = Header { header: 1, file_id, role: self.role };
        let mut line = serde_json::to_vec(&header)?;
        line.push(b'\n');
        let linked = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&line))
            .and_then(|()| fs::hard_link(&temporary, path));
        let _ = fs::remove_file(&temporary);
        match linked {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            linked => linked,
        }
    }

    pub fn is_disabled(&self) -> bool {
        fs::symlink_metadata(self.directory.join(DISABLED)).is_ok()
    }

    /// Leaves [`DISABLED`] in the directory, or takes it away.
    pub(super) fn mark(&self, enabled: bool) -> io::Result<()> {
        let sentinel = self.directory.join(DISABLED);
        if enabled {
            return delete(&sentinel);
        }
        prepare_directory(&self.directory)?;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(sentinel)
            .map(drop)
    }

    /// Deletes every program's files of the months that ended more than `retain_days` ago, then
    /// the oldest left until the rest fit in `max_disk_mb`. This month's go too if they alone do
    /// not fit, and are begun again at the next event.
    pub(super) fn prune(&self, now_ms: u64, retain_days: u32, max_disk_mb: u32) -> io::Result<()> {
        delete_before(&self.directory, Some(oldest_kept_ms(now_ms, retain_days)))?;
        let held = held(&self.directory)?;
        let most = u64::from(max_disk_mb) * MB;
        let mut total: u64 = held.iter().map(|file| file.bytes).sum();
        for file in held {
            if total <= most {
                break;
            }
            delete(&file.path)?;
            total -= file.bytes;
        }
        Ok(())
    }
}

pub(super) fn prepare_directory(path: &Path) -> io::Result<()> {
    if !path.is_dir() {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    }
    let directory = fs::symlink_metadata(path)?;
    // SAFETY: geteuid takes no arguments.
    let owner = unsafe { libc::geteuid() };
    if !directory.is_dir() || directory.uid() != owner {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "it has to be a directory this user owns, and not a link to one",
        ));
    }
    if directory.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The start of the oldest day that is kept.
pub(super) fn oldest_kept_ms(now_ms: u64, retain_days: u32) -> u64 {
    now_ms.saturating_sub(u64::from(retain_days) * DAY_MS)
}

/// Whether the last line was cut short, by a full disk or lost power. A line written straight after
/// it would be lost with it.
fn ends_mid_line(file: &File) -> io::Result<bool> {
    let Some(last) = file.metadata()?.len().checked_sub(1) else { return Ok(false) };
    let mut byte = [0];
    Ok(file.read_at(&mut byte, last)? == 1 && byte != *b"\n")
}

/// Opens a telemetry file to read, and never what a link in its place leads to.
pub fn open_to_read(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

/// The header `file` begins with. None when its first line is not one, or is not whole.
pub fn header_of(file: &File) -> io::Result<Option<Header>> {
    let mut start = vec![0; MAXIMUM_LINE_BYTES];
    let read = file.read_at(&mut start, 0)?;
    let line = start[..read].split_inclusive(|byte| *byte == b'\n').next();
    Ok(line.and_then(Header::of_line))
}

fn open_to_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).append(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

fn random_hex() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    OsRandom.fill_bytes(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Records one event and returns, for a program that runs one command and exits. Says whether
/// it was recorded: it is not while recording is turned off.
pub fn append_once(files: &Files, envelope: &Envelope) -> io::Result<bool> {
    if files.is_disabled() {
        return Ok(false);
    }
    files.append(envelope).map(|()| true)
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::super::event::{ErrorCode, PluginName, Setup, SnapshotTrigger, Subsystem};
    use super::super::{Contents, TelemetryEvent, event::ConfigSnapshot, read};
    use super::*;
    use crate::telemetry::tests::{Scratch, at};

    const NOVEMBER: u64 = 1_796_000_000_000;

    fn error_at(ts_ms: u64) -> Envelope {
        let event =
            TelemetryEvent::FeatureError { subsystem: Subsystem::Canvas, code: ErrorCode::Invalid };
        Envelope::new(ts_ms, event)
    }

    fn files(scratch: &Scratch, role: Role) -> Files {
        Files::new(scratch.path(), role)
    }

    fn contents(path: &Path) -> Contents {
        read(io::BufReader::new(File::open(path).unwrap())).unwrap()
    }

    #[test]
    fn a_file_is_private_and_begins_with_its_header() {
        let scratch = Scratch::new("header");
        files(&scratch, Role::Daemon).append(&error_at(NOVEMBER)).unwrap();

        let path = scratch.path().join("daemon-2026-11.jsonl");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(scratch.path()), mode(&path)), (0o700, 0o600));
        let contents = contents(&path);
        let header = contents.header.expect("the first line is a header");
        assert_eq!(header.role, Role::Daemon);
        assert_eq!(header.file_id.len(), 32);
        let written = fs::read_to_string(&path).unwrap();
        let first_line: serde_json::Value =
            serde_json::from_str(written.lines().next().unwrap()).unwrap();
        assert_eq!(
            first_line,
            serde_json::json!({ "header": 1, "file_id": header.file_id, "role": "daemon" })
        );
        assert_eq!(contents.events, [error_at(NOVEMBER)]);
        assert_eq!(scratch.names(), ["daemon-2026-11.jsonl"], "nothing temporary is left");
    }

    #[test]
    fn programs_beginning_one_file_at_once_leave_one_header_and_every_line() {
        let scratch = Scratch::new("race");
        let together = Barrier::new(8);
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let (files, together) = (files(&scratch, Role::Cli), &together);
                scope.spawn(move || {
                    together.wait();
                    for line in 0..20 {
                        files.append(&error_at(NOVEMBER + writer * 100 + line)).unwrap();
                    }
                });
            }
        });
        let contents = contents(&scratch.path().join("cli-2026-11.jsonl"));
        assert!(contents.header.is_some());
        assert_eq!(contents.events.len(), 160);
        assert_eq!(contents.skipped, super::super::Skipped::default());
    }

    #[test]
    fn an_event_goes_in_the_file_of_its_own_utc_month() {
        let name = |ts_ms| Month::of(ts_ms).file_name(Role::App);
        assert_eq!(name(at(2026, 12, 1)), "app-2026-12.jsonl");
        assert_eq!(name(at(2026, 12, 1) - 1), "app-2026-11.jsonl");
        assert_eq!(name(at(2028, 3, 1) - 1), "app-2028-02.jsonl");
        assert_eq!(name(at(2028, 2, 29)), "app-2028-02.jsonl");
        assert_eq!(name(at(2027, 1, 1) - 1), "app-2026-12.jsonl");
    }

    #[test]
    fn an_event_too_long_for_one_line_is_refused_and_nothing_is_written() {
        let scratch = Scratch::new("long");
        let names = vec![PluginName::new(&"a".repeat(32)).unwrap(); 200];
        let setup = Setup { enabled_plugins: Some(names), ..Setup::default() };
        let snapshot =
            ConfigSnapshot { trigger: SnapshotTrigger::Launch, zeno_version: None, setup };
        let envelope = Envelope::new(NOVEMBER, TelemetryEvent::ConfigSnapshot(snapshot));
        let refused = files(&scratch, Role::App).append(&envelope).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::InvalidData);
        assert!(scratch.names().is_empty());
    }

    #[test]
    fn a_line_cut_short_does_not_take_the_next_one_with_it() {
        let scratch = Scratch::new("cut-short");
        let files = files(&scratch, Role::Cli);
        files.append(&error_at(NOVEMBER)).unwrap();
        let path = scratch.path().join("cli-2026-11.jsonl");
        let whole = fs::read(&path).unwrap();
        fs::write(&path, &whole[..whole.len() - 5]).unwrap();

        files.append(&error_at(NOVEMBER + 1)).unwrap();
        files.append(&error_at(NOVEMBER + 2)).unwrap();
        let contents = contents(&path);
        let dated: Vec<u64> = contents.events.iter().map(|envelope| envelope.ts_ms).collect();
        assert_eq!(dated, [NOVEMBER + 1, NOVEMBER + 2]);
        assert_eq!(contents.skipped, super::super::Skipped { malformed: 1, ..Default::default() });
    }

    #[test]
    fn a_link_in_a_files_place_is_not_written_through() {
        let scratch = Scratch::new("link");
        let elsewhere = scratch.path().join("elsewhere");
        fs::write(&elsewhere, "kept").unwrap();
        std::os::unix::fs::symlink(&elsewhere, scratch.path().join("cli-2026-11.jsonl")).unwrap();
        assert!(files(&scratch, Role::Cli).append(&error_at(NOVEMBER)).is_err());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "kept");
    }

    #[test]
    fn a_command_records_nothing_while_recording_is_off() {
        let scratch = Scratch::new("once");
        let files = files(&scratch, Role::Cli);
        assert!(append_once(&files, &error_at(NOVEMBER)).unwrap());
        files.mark(false).unwrap();
        assert!(!append_once(&files, &error_at(NOVEMBER)).unwrap());
        files.mark(true).unwrap();
        files.mark(true).unwrap();
        assert!(append_once(&files, &error_at(NOVEMBER)).unwrap());
        assert_eq!(contents(&scratch.path().join("cli-2026-11.jsonl")).events.len(), 2);
    }

    #[test]
    fn a_month_is_kept_until_its_last_day_is_too_old() {
        let scratch = Scratch::new("retain");
        let files = files(&scratch, Role::Daemon);
        for name in ["daemon-2026-09.jsonl", "cli-2026-10.jsonl", "daemon-2026-11.jsonl"] {
            fs::write(scratch.path().join(name), "x").unwrap();
        }
        files.prune(at(2026, 11, 30), 30, 256).unwrap();
        assert_eq!(scratch.names(), ["cli-2026-10.jsonl", "daemon-2026-11.jsonl"]);
        files.prune(at(2026, 12, 1), 30, 256).unwrap();
        assert_eq!(scratch.names(), ["daemon-2026-11.jsonl"]);
    }

    #[test]
    fn the_oldest_months_go_first_to_fit_the_disk_limit() {
        let scratch = Scratch::new("limit");
        let files = files(&scratch, Role::Daemon);
        let bytes = vec![b'x'; 600_000];
        let now = at(2026, 12, 13);
        for name in ["daemon-2026-10.jsonl", "cli-2026-11.jsonl", "daemon-2026-12.jsonl"] {
            fs::write(scratch.path().join(name), &bytes).unwrap();
        }
        files.prune(now, 365, 1).unwrap();
        assert_eq!(scratch.names(), ["daemon-2026-12.jsonl"]);

        fs::write(scratch.path().join("daemon-2026-12.jsonl"), [&bytes[..], &bytes].concat())
            .unwrap();
        files.prune(now, 365, 1).unwrap();
        assert!(scratch.names().is_empty(), "this month's file alone is over the limit");
    }

    #[test]
    fn deleting_takes_whole_months_and_never_the_mark_that_recording_is_off() {
        let scratch = Scratch::new("delete");
        for name in ["app-2026-09.jsonl", "cli-2026-10.jsonl", "daemon-2026-11.jsonl", DISABLED] {
            fs::write(scratch.path().join(name), "xyz").unwrap();
        }
        let deleted = delete_before(scratch.path(), Some(at(2026, 11, 1) - 1)).unwrap();
        assert_eq!(deleted.len(), 1, "October had a millisecond to go: {deleted:?}");
        assert_eq!((deleted[0].role, deleted[0].bytes), (Role::App, 3));
        assert_eq!(delete_before(scratch.path(), None).unwrap().len(), 2);
        assert_eq!(scratch.names(), [DISABLED]);
        assert_eq!(held(&scratch.path().join("absent")).unwrap(), []);
    }

    #[test]
    fn nothing_is_deleted_through_a_link_to_a_directory() {
        let scratch = Scratch::new("delete-link");
        let (real, link) = (scratch.path().join("real"), scratch.path().join("link"));
        fs::create_dir(&real).unwrap();
        fs::write(real.join("app-2026-09.jsonl"), "x").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(delete_before(&link, None).is_err());
        assert_eq!(held(&real).unwrap().len(), 1);
    }

    #[test]
    fn pruning_leaves_every_other_file_alone() {
        let scratch = Scratch::new("others");
        let others = [
            ".new-0123",
            "app-2020-01.jsonl.bak",
            "app-2020-13.jsonl",
            "app-2020-1.jsonl",
            "disabled",
            "notes-2020-01.jsonl",
        ];
        for name in others {
            fs::write(scratch.path().join(name), vec![b'x'; 2_000_000]).unwrap();
        }
        fs::create_dir(scratch.path().join("daemon-2020-01.jsonl")).unwrap();
        files(&scratch, Role::App).prune(at(2026, 12, 13), 1, 1).unwrap();
        let mut kept = others.to_vec();
        kept.push("daemon-2020-01.jsonl");
        kept.sort_unstable();
        assert_eq!(scratch.names(), kept);
    }
}
