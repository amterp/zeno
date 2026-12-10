//! A pane's scrollback on disk, so that a daemon restart brings it back.
//!
//! One file per terminal pane, in a private directory beside the socket. A file holds the text of
//! the pane's primary screen ([`crate::screen::Screen::history_text`]) and nothing of the terminal
//! that drew it, so any later libghostty reads it.
//!
//! Nothing here may hold up a pane or a restore: a file that cannot be written is logged and
//! tried again at the pane's next save, and one that cannot be read leaves its pane empty. So
//! files are replaced by rename and never synced. A daemon that crashes leaves whole files, and a
//! machine that loses power can leave a short one, which its recorded length gives away.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use serde::{Deserialize, Serialize};

use crate::canvas::file_name;
use crate::clock;
use crate::pty::Grid;
use crate::screen::{Screen, Settled};

const MAGIC: &str = "muster-scrollback";
const VERSION: u32 = 1;
/// The text is compressed in blocks of this size, so neither side holds a second whole copy.
const BLOCK_BYTES: usize = 1 << 20;
/// More text than any history limit a person would set: a header claiming more is not believed,
/// since the reader allocates what it claims.
const MOST_TEXT_BYTES: u64 = 1 << 32;
const MOST_HEADER_BYTES: u64 = 4096;
/// How long a daemon that is stopping, or a pane that is reopening, waits for saves under way.
pub(crate) const LAST_SAVE: Duration = Duration::from_secs(5);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// What one pane's file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Saved {
    /// The size of the terminal the text was read from. The text rewraps at any other width.
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) text: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Encoding {
    None,
    Lz4Blocks,
}

#[derive(Debug, Serialize, Deserialize)]
struct Header {
    cols: u16,
    rows: u16,
    encoding: Encoding,
    text_bytes: u64,
    saved_at_ms: u64,
}

/// Why a file was not read. Each leaves its pane empty.
#[derive(Debug)]
pub(crate) enum Unreadable {
    /// No file: the pane never printed anything that was saved.
    Missing,
    Io(io::Error),
    /// Not a file this build reads: the reason is for the log.
    Format(String),
}

impl From<io::Error> for Unreadable {
    fn from(error: io::Error) -> Unreadable {
        if error.kind() == io::ErrorKind::NotFound {
            Unreadable::Missing
        } else {
            Unreadable::Io(error)
        }
    }
}

fn format(why: impl Into<String>) -> Unreadable {
    Unreadable::Format(why.into())
}

/// The file's bytes for `saved`.
fn encode(saved: &Saved, saved_at_ms: u64) -> Vec<u8> {
    let header = Header {
        cols: saved.cols,
        rows: saved.rows,
        encoding: Encoding::Lz4Blocks,
        text_bytes: saved.text.len() as u64,
        saved_at_ms,
    };
    let mut bytes = format!("{MAGIC} {VERSION}\n").into_bytes();
    serde_json::to_writer(&mut bytes, &header).expect("a header of numbers and a name encodes");
    bytes.push(b'\n');
    for block in saved.text.chunks(BLOCK_BYTES) {
        let compressed = lz4_flex::block::compress(block);
        bytes.extend_from_slice(&length(block));
        bytes.extend_from_slice(&length(&compressed));
        bytes.extend_from_slice(&compressed);
    }
    bytes
}

/// A block's length as the file holds it. A block is 1 MiB of text at most, and LZ4 grows what
/// it cannot compress by under half a percent.
fn length(block: &[u8]) -> [u8; 4] {
    u32::try_from(block.len()).expect("a block of at most 1 MiB, compressed or not").to_le_bytes()
}

fn decode(bytes: &[u8]) -> Result<Saved, Unreadable> {
    let (first, rest) = line(bytes).ok_or_else(|| format("it has no first line"))?;
    let version = std::str::from_utf8(first)
        .ok()
        .and_then(|first| first.strip_prefix(MAGIC))
        .and_then(|version| version.trim().parse::<u32>().ok())
        .ok_or_else(|| format("it does not begin as a scrollback file does"))?;
    if version != VERSION {
        return Err(format(format!("it is version {version}, and this daemon reads {VERSION}")));
    }
    let (header, body) = line(rest).ok_or_else(|| format("its header is cut short"))?;
    let header: Header = serde_json::from_slice(header)
        .map_err(|error| format(format!("its header does not parse: {error}")))?;
    if header.text_bytes > MOST_TEXT_BYTES {
        return Err(format(format!("its header claims {} bytes of text", header.text_bytes)));
    }
    let length = usize::try_from(header.text_bytes).map_err(|_| format("it is too long"))?;
    let text = match header.encoding {
        Encoding::None => body.to_vec(),
        Encoding::Lz4Blocks => blocks(body, length)?,
    };
    if text.len() != length {
        return Err(format(format!(
            "it holds {} bytes of text and its header says {length}",
            text.len()
        )));
    }
    Ok(Saved { cols: header.cols, rows: header.rows, text })
}

fn line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = bytes.iter().position(|&byte| byte == b'\n')?;
    (end as u64 <= MOST_HEADER_BYTES).then(|| (&bytes[..end], &bytes[end + 1..]))
}

fn blocks(mut body: &[u8], length: usize) -> Result<Vec<u8>, Unreadable> {
    let mut text = Vec::with_capacity(length);
    while !body.is_empty() {
        let Some((sizes, rest)) = body.split_first_chunk::<8>() else {
            return Err(format("a block's sizes are cut short"));
        };
        let raw = u32::from_le_bytes([sizes[0], sizes[1], sizes[2], sizes[3]]) as usize;
        let compressed = u32::from_le_bytes([sizes[4], sizes[5], sizes[6], sizes[7]]) as usize;
        if raw > BLOCK_BYTES || compressed > rest.len() || text.len() + raw > length {
            return Err(format("a block is cut short or larger than its file allows"));
        }
        let block = lz4_flex::block::decompress(&rest[..compressed], raw)
            .map_err(|error| format(format!("a block does not decompress: {error}")))?;
        if block.len() != raw {
            return Err(format("a block decompresses to another size than it says"));
        }
        text.extend_from_slice(&block);
        body = &rest[compressed..];
    }
    Ok(text)
}

/// The directory of saved scrollback beside one daemon's socket.
#[derive(Debug)]
pub(crate) struct Store {
    directory: PathBuf,
    /// Whether scrollback is kept: `persist_scrollback`.
    on: AtomicBool,
    /// How many times that has changed.
    switched: AtomicU64,
}

impl Store {
    pub(crate) fn beside(socket: &Path) -> Store {
        let mut directory = socket.as_os_str().to_os_string();
        directory.push(".scrollback");
        Store {
            directory: PathBuf::from(directory),
            on: AtomicBool::new(true),
            switched: AtomicU64::new(0),
        }
    }

    pub(crate) fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Turns saving on or off. Off deletes what was saved: it is how a person takes their
    /// history off the disk.
    pub(crate) fn set_on(&self, on: bool) {
        if self.on.swap(on, Ordering::Relaxed) == on {
            return;
        }
        self.switched.fetch_add(1, Ordering::Relaxed);
        if !on {
            self.clear();
        }
    }

    pub(crate) fn switched(&self) -> u64 {
        self.switched.load(Ordering::Relaxed)
    }

    pub(crate) fn path(&self, pane: &str) -> PathBuf {
        self.directory.join(file_name(pane))
    }

    pub(crate) fn read(&self, pane: &str) -> Result<Saved, Unreadable> {
        match self.check_directory() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Unreadable::Missing);
            }
            checked => checked?,
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(pane))?;
        if !file.metadata()?.is_file() {
            return Err(format("it is not a regular file"));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        decode(&bytes)
    }

    /// The text saved for `pane`, or none, with the reason logged, when there is nothing this
    /// daemon can read.
    pub(crate) fn load(&self, pane: &str) -> Option<Saved> {
        if !self.on() {
            return None;
        }
        match self.read(pane) {
            Ok(saved) => Some(saved),
            Err(Unreadable::Missing) => {
                log::debug("daemon.scrollback.none_saved", fields! { "pane" => pane });
                None
            }
            Err(Unreadable::Io(error)) => {
                self.unreadable(pane, &error.to_string());
                None
            }
            Err(Unreadable::Format(why)) => {
                self.unreadable(pane, &why);
                None
            }
        }
    }

    fn unreadable(&self, pane: &str, why: &str) {
        log::warn(
            "daemon.scrollback.unreadable",
            fields! {
                "pane" => pane,
                "file" => self.path(pane).display(),
                "why" => why,
                "impact" => "the pane starts with no scrollback; the file is replaced at the \
                             pane's next save",
                "check" => "whether the machine lost power mid-save, or a newer Muster wrote \
                            the file",
            },
        );
    }

    pub(crate) fn write(&self, pane: &str, saved: &Saved) -> io::Result<()> {
        self.prepare_directory()?;
        let bytes = encode(saved, clock::now_ms());
        let (temporary, mut file) = self.temporary()?;
        let written = file.write_all(&bytes).and_then(|()| fs::rename(&temporary, self.path(pane)));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    pub(crate) fn remove(&self, pane: &str) {
        match fs::remove_file(self.path(pane)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => log::warn(
                "daemon.scrollback.not_removed",
                fields! {
                    "file" => self.path(pane).display(),
                    "error" => error,
                    "impact" => "a pane of this name restored later starts with this history",
                },
            ),
        }
    }

    /// Deletes every file but those of the panes in `kept`.
    pub(crate) fn sweep(&self, kept: &HashSet<String>) {
        let kept: HashSet<String> = kept.iter().map(|pane| file_name(pane)).collect();
        self.delete(|name| !kept.contains(name));
    }

    fn clear(&self) {
        self.delete(|_| true);
    }

    fn delete(&self, unwanted: impl Fn(&str) -> bool) {
        let entries = match self.check_directory().and_then(|()| fs::read_dir(&self.directory)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => return self.not_deleted(&error),
        };
        for entry in entries {
            let removed = entry.and_then(|entry| {
                let name = entry.file_name();
                let wanted = name.to_str().is_none_or(|name| !unwanted(name));
                if wanted || !entry.file_type()?.is_file() {
                    return Ok(());
                }
                fs::remove_file(entry.path())
            });
            if let Err(error) = removed {
                self.not_deleted(&error);
            }
        }
    }

    fn not_deleted(&self, error: &io::Error) {
        log::warn(
            "daemon.scrollback.not_deleted",
            fields! {
                "directory" => self.directory.display(),
                "error" => error,
                "impact" => "saved scrollback that should be gone is still on disk",
                "fix" => "delete the directory by hand; the daemon makes it again",
            },
        );
    }

    fn temporary(&self) -> io::Result<(PathBuf, File)> {
        loop {
            let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = self.directory.join(format!(".tmp-{}-{nonce}", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            {
                Ok(file) => return Ok((path, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn prepare_directory(&self) -> io::Result<()> {
        match DirBuilder::new().mode(0o700).create(&self.directory) {
            Ok(()) => keep_out_of_backups(&self.directory),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        self.check_directory()
    }

    fn check_directory(&self) -> io::Result<()> {
        let directory = fs::symlink_metadata(&self.directory)?;
        // SAFETY: geteuid takes no arguments.
        let owner = unsafe { libc::geteuid() };
        if !directory.is_dir()
            || directory.uid() != owner
            || directory.permissions().mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the scrollback store must be a private directory owned by this user",
            ));
        }
        Ok(())
    }
}

/// Marks `directory` as Time Machine marks one given to `tmutil addexclusion`: the files change
/// every few seconds and are worth nothing once their daemon's panes are gone.
#[cfg(target_os = "macos")]
fn keep_out_of_backups(directory: &Path) {
    use std::os::unix::ffi::OsStrExt;

    /// The string `com.apple.backupd` as a binary property list.
    const BACKUPD: &[u8] = b"bplist00\x5f\x10\x11com.apple.backupd\x08\
        \0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
    let name = c"com.apple.metadata:com_apple_backup_excludeItem";
    let Ok(path) = std::ffi::CString::new(directory.as_os_str().as_bytes()) else { return };
    // SAFETY: `path` and `name` are C strings, and `BACKUPD` is valid for the length given.
    let set = unsafe {
        libc::setxattr(path.as_ptr(), name.as_ptr(), BACKUPD.as_ptr().cast(), BACKUPD.len(), 0, 0)
    };
    if set != 0 {
        log::warn(
            "daemon.scrollback.backed_up",
            fields! {
                "directory" => directory.display(),
                "error" => io::Error::last_os_error(),
                "impact" => "Time Machine backs up saved scrollback, which changes constantly",
                "fix" => "tmutil addexclusion on the directory",
            },
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn keep_out_of_backups(_directory: &Path) {}

enum Job {
    Save(String, Saved),
    Remove(String),
    Flushed(Sender<()>),
}

/// The thread that writes panes' files, so that no pane's reader waits on a disk. Jobs run in
/// the order they were sent, which is what lets a pane made under an old pane's name remove that
/// pane's file after the old pane's last save.
#[derive(Debug)]
pub(crate) struct Saver {
    store: Arc<Store>,
    jobs: Mutex<Sender<Job>>,
}

impl Saver {
    pub(crate) fn start(store: Arc<Store>) -> Saver {
        let (jobs, asked) = mpsc::channel();
        let files = Arc::clone(&store);
        let thread = std::thread::Builder::new()
            .name("scrollback".into())
            .spawn(move || run(&files, &asked));
        if let Err(error) = thread {
            log::error(
                "daemon.scrollback.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "no pane's scrollback is saved, so a daemon restart brings \
                                 panes back without it",
                    "check" => "whether the daemon is out of threads",
                },
            );
        }
        Saver { store, jobs: Mutex::new(jobs) }
    }

    /// The terminal a restored or reopened pane starts with: its saved scrollback above a blank
    /// screen. None when nothing was saved for it, or nothing this daemon can read.
    ///
    /// Waits for saves already asked for, since a pane reopened a moment after it closed is
    /// saved by the close.
    pub(crate) fn brought_back(&self, pane: &str, grid: Grid, settled: &Settled) -> Option<Screen> {
        self.flush(LAST_SAVE);
        let saved = self.store.load(pane)?;
        let mut screen = Screen::new(grid, settled).ok()?;
        screen.restore_history(&saved.text);
        Some(screen)
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn save(&self, pane: &str, saved: Saved) {
        if self.store.on() {
            self.send(Job::Save(pane.to_string(), saved));
        }
    }

    pub(crate) fn remove(&self, pane: &str) {
        self.send(Job::Remove(pane.to_string()));
    }

    /// Waits until every save asked for so far is on disk. False when `within` ran out first.
    pub(crate) fn flush(&self, within: Duration) -> bool {
        let (flushed, done) = mpsc::channel();
        self.send(Job::Flushed(flushed));
        !matches!(done.recv_timeout(within), Err(RecvTimeoutError::Timeout))
    }

    fn send(&self, job: Job) {
        // With no thread there is no receiver, and that was logged when it failed to start.
        let _ = poison::lock(&self.jobs, "daemon.scrollback.jobs").send(job);
    }
}

fn run(store: &Store, jobs: &Receiver<Job>) {
    for job in jobs {
        match job {
            // Asked for before saving was turned off, and not wanted on disk after it.
            Job::Save(_, _) if !store.on() => {}
            Job::Save(pane, saved) => {
                if let Err(error) = store.write(&pane, &saved) {
                    log::warn(
                        "daemon.scrollback.not_saved",
                        fields! {
                            "pane" => pane,
                            "file" => store.path(&pane).display(),
                            "error" => error,
                            "impact" => "a daemon restart brings this pane back with the \
                                         scrollback of its last save, or none",
                            "check" => "the disk's free space, and that the directory is this \
                                        user's and private",
                        },
                    );
                }
            }
            Job::Remove(pane) => store.remove(&pane),
            Job::Flushed(done) => drop(done.send(())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (PathBuf, Store) {
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("muster-sb-{}-{nonce}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let store = Store::beside(&directory.join("daemon.sock"));
        (directory, store)
    }

    fn saved(text: &[u8]) -> Saved {
        Saved { cols: 120, rows: 40, text: text.to_vec() }
    }

    fn why(result: Result<Saved, Unreadable>) -> String {
        match result {
            Err(Unreadable::Format(why)) => why,
            other => panic!("expected a file that is refused, got {other:?}"),
        }
    }

    #[test]
    fn a_saved_pane_reads_back_whatever_its_name_and_size() {
        let (directory, store) = scratch();
        let long: Vec<u8> = (0..3 * BLOCK_BYTES + 17).map(|at| b"muster\r\n"[at % 8]).collect();
        for (pane, text) in [("p2tfb4t90q", &b"one\r\ntwo"[..]), ("../odd name", &long), ("e", b"")]
        {
            store.write(pane, &saved(text)).unwrap();
            assert_eq!(store.read(pane).unwrap(), saved(text));
        }
        let on_disk = fs::metadata(store.path("../odd name")).unwrap().len();
        assert!(on_disk < long.len() as u64 / 10, "repetitive text is stored compressed");
        assert_eq!(store.path("../odd name").parent(), store.path("e").parent());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_file_written_plain_is_read_too() {
        let plain = b"muster-scrollback 1\n\
            {\"cols\":80,\"rows\":24,\"encoding\":\"none\",\"text_bytes\":3,\"saved_at_ms\":0}\nabc";
        assert_eq!(decode(plain).unwrap(), Saved { cols: 80, rows: 24, text: b"abc".to_vec() });
    }

    #[test]
    fn a_file_this_build_cannot_trust_is_refused_with_the_reason() {
        let whole = encode(&saved(&b"some history\r\n".repeat(200_000)), 0);
        assert!(decode(&whole).is_ok());

        assert!(why(decode(&whole[..whole.len() - 1])).contains("cut short"));
        assert!(why(decode(&whole[..whole.len() / 2])).contains("cut short"));
        assert!(why(decode(b"")).contains("no first line"));
        assert!(why(decode(b"{\"tabs\":[]}\n")).contains("does not begin"));

        let newer = String::from_utf8_lossy(&whole).replacen("scrollback 1", "scrollback 2", 1);
        assert!(why(decode(newer.as_bytes())).contains("version 2"));

        let unknown = b"muster-scrollback 1\n{\"cols\":1,\"rows\":1,\"encoding\":\"zstd\",\
            \"text_bytes\":0,\"saved_at_ms\":0}\n";
        assert!(why(decode(unknown)).contains("does not parse"));

        let mut longer = whole.clone();
        let extra = lz4_flex::block::compress(b"x");
        longer.extend_from_slice(&1u32.to_le_bytes());
        longer.extend_from_slice(&length(&extra));
        longer.extend_from_slice(&extra);
        assert!(why(decode(&longer)).contains("larger than its file allows"));

        let claims = b"muster-scrollback 1\n{\"cols\":1,\"rows\":1,\"encoding\":\"none\",\
            \"text_bytes\":99999999999999,\"saved_at_ms\":0}\n";
        assert!(why(decode(claims)).contains("claims"));
    }

    #[test]
    fn the_files_are_private_and_a_link_is_not_followed() {
        let (directory, store) = scratch();
        store.write("p1", &saved(b"secret")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(store.path("p1").parent().unwrap()), 0o700);
        assert_eq!(mode(&store.path("p1")), 0o600);

        std::os::unix::fs::symlink(store.path("p1"), store.path("p2")).unwrap();
        assert!(matches!(store.read("p2"), Err(Unreadable::Io(_))));
        assert!(store.load("p2").is_none());
        assert!(matches!(store.read("p3"), Err(Unreadable::Missing)));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_sweep_keeps_the_named_panes_and_turning_saving_off_keeps_none() {
        let (directory, store) = scratch();
        for pane in ["p1", "p2", "Odd/Name"] {
            store.write(pane, &saved(b"x")).unwrap();
        }
        store.sweep(&HashSet::from(["p1".to_string(), "Odd/Name".to_string()]));
        assert!(store.read("p1").is_ok() && store.read("Odd/Name").is_ok());
        assert!(matches!(store.read("p2"), Err(Unreadable::Missing)));

        store.set_on(false);
        assert!(matches!(store.read("p1"), Err(Unreadable::Missing)));
        assert!(matches!(store.read("Odd/Name"), Err(Unreadable::Missing)));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn saves_and_removals_happen_in_the_order_asked_and_none_once_saving_is_off() {
        let (directory, store) = scratch();
        let saver = Saver::start(Arc::new(store));
        saver.save("p1", saved(b"the old pane"));
        saver.remove("p1");
        saver.save("p2", saved(b"kept"));
        assert!(saver.flush(Duration::from_secs(10)));
        assert!(matches!(saver.store().read("p1"), Err(Unreadable::Missing)));
        assert_eq!(saver.store().read("p2").unwrap().text, b"kept");

        saver.store().set_on(false);
        saver.save("p3", saved(b"not wanted"));
        assert!(saver.flush(Duration::from_secs(10)));
        assert!(matches!(saver.store().read("p3"), Err(Unreadable::Missing)));
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_directory_is_marked_as_time_machine_marks_an_exclusion() {
        use std::os::unix::ffi::OsStrExt;

        let (directory, store) = scratch();
        store.write("p1", &saved(b"x")).unwrap();
        let path = store.path("p1");
        let path = std::ffi::CString::new(path.parent().unwrap().as_os_str().as_bytes()).unwrap();
        let mut value = [0u8; 128];
        // SAFETY: both strings are C strings and `value` is valid for the length given.
        let length = unsafe {
            libc::getxattr(
                path.as_ptr(),
                c"com.apple.metadata:com_apple_backup_excludeItem".as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        assert_eq!(length, 61, "{}", io::Error::last_os_error());
        assert!(value.starts_with(b"bplist00"));
        fs::remove_dir_all(directory).unwrap();
    }
}
