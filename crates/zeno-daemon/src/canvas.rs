//! A canvas document on disk. Its revision and bytes commit together.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};
use std::time::Duration;

use prost::Message as _;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;

use crate::clock;
use crate::persist::{self, Loaded, State};

mod requests;
mod script_errors;
pub(crate) use requests::{Answer, Failure, FailureKind, create, serve};
pub(crate) use script_errors::report as report_script_errors;

use zeno_core::canvas::{CanvasImageType, MAX_BODY, validate_title};
const MAX_HEADER: usize = proto::connection::LARGEST_MESSAGE as usize;
const MAGIC: &[u8; 6] = b"ZENOC1";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct Store {
    directory: PathBuf,
    parent_synced: Mutex<bool>,
    lifetime: RwLock<()>,
    kept: Mutex<Option<References>>,
    directory_seen: AtomicBool,
}

#[derive(Debug)]
struct References {
    saved: HashSet<String>,
    recovery: HashSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Canvas {
    recovering: Mutex<bool>,
    /// The newest report of the page's script errors, with the revision it is about.
    script_errors: Mutex<Option<(u64, proto::CanvasScriptErrors)>>,
}

#[derive(Debug)]
pub(crate) struct Document {
    pub(crate) revision: u64,
    pub(crate) content: proto::CanvasDocument,
}

impl Canvas {
    pub(crate) fn recovering(&self) -> bool {
        *poison::lock(&self.recovering, "daemon.canvas")
    }

    /// Keeps `errors` as what is known of `revision`'s page, or nothing of any page when the
    /// page's scripts did not run.
    pub(crate) fn report_script_errors(
        &self,
        revision: u64,
        errors: Option<proto::CanvasScriptErrors>,
    ) {
        *poison::lock(&self.script_errors, "daemon.canvas") =
            errors.map(|errors| (revision, errors));
    }

    /// What was reported of `revision`'s page, and nothing of any other revision's.
    pub(crate) fn script_errors(&self, revision: u64) -> Option<proto::CanvasScriptErrors> {
        poison::lock(&self.script_errors, "daemon.canvas")
            .as_ref()
            .filter(|(reported, _)| *reported == revision)
            .map(|(_, errors)| errors.clone())
    }
}

impl Document {
    pub(crate) fn metadata(&self, opened_by: Option<String>) -> proto::Canvas {
        proto::Canvas {
            revision: self.revision,
            kind: self.content.kind,
            title: self.content.title.clone(),
            bytes: self.content.body.len() as u64,
            opened_by,
            daemon: self.content.daemon.clone(),
        }
    }
}

/// What is said of a canvas before its first write, which makes revision 1 and its file.
pub(crate) fn nothing_written(opened_by: Option<String>) -> proto::Canvas {
    proto::Canvas { opened_by, ..proto::Canvas::default() }
}

/// Why a canvas that holds nothing cannot be read or pictured.
pub(crate) fn nothing_written_refusal(pane: &str) -> String {
    format!("nothing is written to canvas {pane} yet")
}

#[derive(Clone, PartialEq, prost::Message)]
struct Header {
    #[prost(uint64, tag = "1")]
    revision: u64,
    #[prost(int32, tag = "2")]
    kind: i32,
    #[prost(string, tag = "3")]
    title: String,
    #[prost(string, tag = "4")]
    image_type: String,
    #[prost(uint32, tag = "5")]
    length: u32,
    #[prost(string, tag = "6")]
    daemon: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    BeforeRename,
    AfterRename,
}

#[derive(Debug)]
pub(crate) struct WriteError {
    pub(crate) stage: Stage,
    pub(crate) error: io::Error,
}

impl Store {
    pub(crate) fn beside(socket: &Path) -> Self {
        let mut directory = socket.as_os_str().to_os_string();
        directory.push(".canvases");
        Self {
            directory: PathBuf::from(directory),
            parent_synced: Mutex::new(false),
            lifetime: RwLock::new(()),
            kept: Mutex::new(None),
            directory_seen: AtomicBool::new(false),
        }
    }

    pub(crate) fn initialize_saved(
        &self,
        state_path: &Path,
        state_known: bool,
        state: Option<&State>,
    ) {
        let backups = match persist::recovery_files(state_path) {
            Ok(backups) => backups,
            Err(error) => {
                log::warn(
                    "daemon.canvas.collection_off",
                    fields! {
                        "state" => state_path.display(),
                        "error" => error,
                        "impact" => "could not check for state backups; canvas collection is off",
                    },
                );
                return;
            }
        };
        let mut recovery = HashSet::new();
        for (aside, corrupt) in backups {
            if !corrupt && let Loaded::State(state) = persist::load_recorded_state(&aside) {
                recovery.extend(state.canvas_names().map(str::to_owned));
            } else {
                collection_off(&aside);
                return;
            }
        }
        if !state_known {
            return;
        }
        let saved = state.into_iter().flat_map(State::canvas_names).map(str::to_owned).collect();
        *poison::lock(&self.kept, "daemon.canvas.kept") = Some(References { saved, recovery });
        self.directory_seen.store(self.directory.exists(), Ordering::Relaxed);
    }

    pub(crate) fn keep_recovery(&self, backup: &Path) {
        let recovered = persist::load_recorded_state(backup);
        let mut kept = poison::lock(&self.kept, "daemon.canvas.kept");
        if let Some(refs) = kept.as_mut() {
            if let Loaded::State(state) = recovered {
                refs.recovery.extend(state.canvas_names().map(str::to_owned));
            } else {
                *kept = None;
                collection_off(backup);
            }
        }
    }

    pub(crate) fn saved_state<'a>(&self, names: impl Iterator<Item = &'a str>, durable: bool) {
        if let Some(kept) = poison::lock(&self.kept, "daemon.canvas.kept").as_mut() {
            if durable {
                kept.saved.clear();
            }
            kept.saved.extend(names.map(str::to_owned));
        }
    }

    pub(crate) fn can_collect(&self) -> bool {
        self.directory_seen.load(Ordering::Relaxed)
            && poison::lock(&self.kept, "daemon.canvas.kept").is_some()
    }

    pub(crate) fn sweep<'a>(&self, names: impl Iterator<Item = &'a str>) {
        let files = {
            let kept = poison::lock(&self.kept, "daemon.canvas.kept");
            let Some(kept) = kept.as_ref() else { return };
            kept.saved
                .iter()
                .chain(&kept.recovery)
                .map(|name| file_name(name))
                .chain(names.map(file_name))
                .collect::<HashSet<_>>()
        };
        if let Err(error) = self.delete_unreferenced(&files) {
            log::warn(
                "daemon.canvas.sweep_failed",
                fields! { "directory" => self.directory.display(), "error" => error },
            );
        }
    }

    fn delete_unreferenced(&self, files: &HashSet<String>) -> io::Result<()> {
        match self.check_directory() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            found => found?,
        }
        let mut deleted = false;
        for entry in fs::read_dir(&self.directory)? {
            match entry.and_then(|entry| delete_unreferenced_entry(&entry, files)) {
                Ok(removed) => deleted |= removed,
                Err(error) => log::warn(
                    "daemon.canvas.sweep_entry_failed",
                    fields! { "directory" => self.directory.display(), "error" => error },
                ),
            }
        }
        if deleted {
            sync_directory(&self.directory)?;
        }
        Ok(())
    }

    pub(crate) fn operation(&self) -> RwLockReadGuard<'_, ()> {
        poison::read(&self.lifetime, "daemon.canvas.lifetime")
    }

    pub(crate) fn exclusive(&self) -> RwLockWriteGuard<'_, ()> {
        match self.lifetime.try_write() {
            Ok(exclusive) => return exclusive,
            Err(TryLockError::WouldBlock) => log::debug("daemon.canvas.exclusive_wait", fields! {}),
            Err(TryLockError::Poisoned(_)) => {}
        }
        poison::write(&self.lifetime, "daemon.canvas.lifetime")
    }

    pub(crate) fn drain_for_handoff(&self, within: Duration) -> bool {
        let deadline = clock::machine_now() + within;
        if !matches!(self.lifetime.try_write(), Err(TryLockError::WouldBlock)) {
            return true;
        }
        log::debug("daemon.handoff.canvas_wait", fields! {});
        while clock::machine_now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            if !matches!(self.lifetime.try_write(), Err(TryLockError::WouldBlock)) {
                return true;
            }
        }
        false
    }

    pub(crate) fn path(&self, pane: &str) -> PathBuf {
        self.directory.join(file_name(pane))
    }

    pub(crate) fn read(&self, pane: &str) -> io::Result<Document> {
        self.check_directory()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(pane))?;
        read_document(file)
    }

    pub(crate) fn write(
        &self,
        pane: &str,
        document: &Document,
        creating: bool,
        at: impl Fn(Stage) -> io::Result<()>,
    ) -> Result<(), WriteError> {
        let before = |error| WriteError { stage: Stage::BeforeRename, error };
        let after = |error| WriteError { stage: Stage::AfterRename, error };
        let header = Header {
            revision: document.revision,
            kind: document.content.kind,
            title: document.content.title.clone(),
            image_type: document.content.image_type.clone(),
            length: u32::try_from(document.content.body.len())
                .map_err(|error| before(io::Error::other(error)))?,
            daemon: document.content.daemon.clone(),
        };
        let header_bytes = header.encode_to_vec();
        let length = u32::try_from(header_bytes.len())
            .ok()
            .filter(|&length| length as usize <= MAX_HEADER)
            .ok_or_else(|| before(io::Error::other("the canvas header exceeds a daemon frame")))?;
        self.prepare_directory().map_err(before)?;
        let path = self.path(pane);
        match fs::symlink_metadata(&path) {
            Ok(_) if creating => {
                return Err(before(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "a canvas file of this name already exists",
                )));
            }
            Ok(metadata) if !metadata.is_file() => {
                return Err(before(io::Error::other("the canvas path is not a regular file")));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && creating => {}
            Err(error) => return Err(before(error)),
        }
        let (temp, mut file) = self.temporary().map_err(before)?;
        let prepared = (|| {
            file.write_all(MAGIC)?;
            file.write_all(&length.to_be_bytes())?;
            file.write_all(&header_bytes)?;
            file.write_all(&document.content.body)?;
            file.sync_all()?;
            at(Stage::BeforeRename)?;
            fs::rename(&temp, &path)
        })();
        if let Err(error) = prepared {
            let _ = fs::remove_file(&temp);
            return Err(before(error));
        }
        at(Stage::AfterRename).map_err(after)?;
        sync_directory(&self.directory).map_err(after)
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
        let mut synced = poison::lock(&self.parent_synced, "daemon.canvas.directory");
        match DirBuilder::new().mode(0o700).create(&self.directory) {
            Ok(()) => *synced = false,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        self.check_directory()?;
        self.directory_seen.store(true, Ordering::Relaxed);
        if !*synced {
            sync_directory(parent(&self.directory))?;
            *synced = true;
        }
        Ok(())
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
                "the canvas store must be a private directory owned by this user",
            ));
        }
        Ok(())
    }
}

fn collection_off(aside: &Path) {
    log::warn(
        "daemon.canvas.collection_off",
        fields! {
            "aside" => aside.display(),
            "impact" => "canvas collection is off; closed canvas documents accumulate",
            "fix" => "after recovering anything you need from the state backup, remove it and \
                      restart the daemon to turn collection back on",
        },
    );
}

fn delete_unreferenced_entry(entry: &fs::DirEntry, files: &HashSet<String>) -> io::Result<bool> {
    let name = entry.file_name();
    let Some(name) = name.to_str() else { return Ok(false) };
    if files.contains(name) || !entry.file_type()?.is_file() {
        return Ok(false);
    }
    let path = entry.path();
    if temporary_name(name) || (document_name(name) && has_magic(&path)?) {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|part| !part.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// A pane's name as a file's: any name a pane may have, with nothing a path reads as a
/// separator or a parent.
pub(crate) fn file_name(pane: &str) -> String {
    if pane.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !pane.is_empty()
    {
        return pane.to_string();
    }
    let mut name = String::with_capacity(1 + pane.len() * 2);
    name.push('~');
    for byte in pane.bytes() {
        write!(name, "{byte:02x}").expect("writing to a string cannot fail");
    }
    name
}

fn temporary_name(name: &str) -> bool {
    name.strip_prefix(".tmp-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, nonce)| pid.parse::<u32>().is_ok() && nonce.parse::<u64>().is_ok())
}

fn document_name(name: &str) -> bool {
    if let Some(encoded) = name.strip_prefix('~') {
        if encoded.len() % 2 != 0 || encoded.len() > 128 {
            return false;
        }
        let Ok(decoded) = encoded
            .as_bytes()
            .chunks(2)
            .map(|pair| {
                let pair = std::str::from_utf8(pair).map_err(|_| ())?;
                u8::from_str_radix(pair, 16).map_err(|_| ())
            })
            .collect::<Result<Vec<_>, _>>()
        else {
            return false;
        };
        let Ok(pane) = std::str::from_utf8(&decoded) else { return false };
        return crate::session::valid_name("pane", pane).is_ok() && file_name(pane) == name;
    }
    crate::session::valid_name("pane", name).is_ok() && file_name(name) == name
}

fn has_magic(path: &Path) -> io::Result<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut magic = [0; MAGIC.len()];
    match file.read_exact(&mut magic) {
        Ok(()) => Ok(magic == *MAGIC),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

fn read_document(mut file: File) -> io::Result<Document> {
    let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("the canvas path is not a regular file"));
    }
    let mut magic = [0; MAGIC.len()];
    file.read_exact(&mut magic)?;
    if magic != *MAGIC {
        return Err(invalid("unrecognized canvas file format"));
    }
    let mut length = [0; 4];
    file.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_HEADER {
        return Err(invalid("the canvas header exceeds a daemon frame"));
    }
    let mut header = vec![0; length];
    file.read_exact(&mut header)?;
    let header = Header::decode(header.as_slice()).map_err(|error| invalid(&error.to_string()))?;
    let body_length = header.length as usize;
    if header.revision == 0
        || body_length > MAX_BODY
        || metadata.len() != (MAGIC.len() + 4 + length + body_length) as u64
    {
        return Err(invalid("invalid canvas revision or file length"));
    }
    let mut body = vec![0; body_length];
    file.read_exact(&mut body)?;
    let content = proto::CanvasDocument {
        kind: header.kind,
        body,
        title: header.title,
        image_type: header.image_type,
        daemon: header.daemon,
    };
    validate(&content).map_err(|why| invalid(&why))?;
    Ok(Document { revision: header.revision, content })
}

pub(crate) fn validate(document: &proto::CanvasDocument) -> Result<(), String> {
    if document.body.len() > MAX_BODY {
        return Err("a canvas document is at most 12 MiB".to_string());
    }
    validate_title(&document.title)?;
    zeno_core::canvas::validate_machine(proto::canvas::kind(document.kind()), &document.daemon)?;
    match document.kind() {
        proto::CanvasKind::Markdown | proto::CanvasKind::Html => {
            if !document.image_type.is_empty() {
                return Err("a Markdown or HTML canvas has no image type".to_string());
            }
            std::str::from_utf8(&document.body)
                .map_err(|_| "canvas text must be UTF-8".to_string())?;
        }
        proto::CanvasKind::Image => {
            if !image_is(&document.image_type, &document.body) {
                return Err(format!("the canvas bytes do not read as {}", document.image_type));
            }
        }
        proto::CanvasKind::Url => {
            if !document.image_type.is_empty() {
                return Err("a URL canvas has no image type".to_string());
            }
            zeno_core::canvas::validate_url(&document.body)?;
        }
        proto::CanvasKind::Unspecified => {
            return Err("the canvas document needs a kind".to_string());
        }
    }
    Ok(())
}

fn image_is(kind: &str, bytes: &[u8]) -> bool {
    CanvasImageType::from_media_type(kind).is_some_and(|kind| kind.matches(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (PathBuf, Store) {
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("zeno-cv-{}-{nonce}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let store = Store::beside(&directory.join("daemon.sock"));
        (directory, store)
    }

    fn markdown(revision: u64, body: &str) -> Document {
        Document {
            revision,
            content: proto::CanvasDocument {
                kind: proto::CanvasKind::Markdown.into(),
                body: body.as_bytes().to_vec(),
                ..proto::CanvasDocument::default()
            },
        }
    }

    #[test]
    fn a_document_read_back_has_its_bytes_and_revision_together() {
        let (directory, store) = scratch();
        let first = markdown(1, "# Erste");
        store.write("p1", &first, true, |_| Ok(())).unwrap();
        let second = markdown(2, "# Deuxième");
        store.write("p1", &second, false, |_| Ok(())).unwrap();
        let read = store.read("p1").unwrap();
        assert_eq!(read.revision, second.revision);
        assert_eq!(read.content, second.content);
        assert_eq!(fs::metadata(store.path("p1")).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_failed_sync_reports_whether_the_rename_happened() {
        let (directory, store) = scratch();
        let first = markdown(1, "old");
        store.write("p1", &first, true, |_| Ok(())).unwrap();
        let second = markdown(2, "new");
        for (stage, expected) in [(Stage::BeforeRename, &first), (Stage::AfterRename, &second)] {
            let error = store
                .write("p1", &second, false, |at| {
                    if stage == at { Err(io::Error::other("injected I/O failure")) } else { Ok(()) }
                })
                .unwrap_err();
            assert_eq!(error.stage, stage);
            assert_eq!(error.error.to_string(), "injected I/O failure");
            let read = store.read("p1").unwrap();
            assert_eq!(read.revision, expected.revision);
            assert_eq!(read.content, expected.content);
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pane_names_are_just_file_names() {
        let (directory, store) = scratch();
        for pane in ["paper", "PAPER", "..", "x/../paper", "/paper", "~5041504552"] {
            let document = markdown(1, pane);
            store.write(pane, &document, true, |_| Ok(())).unwrap();
            assert_eq!(store.path(pane).parent(), Some(store.directory.as_path()));
            assert_eq!(store.read(pane).unwrap().content, document.content);
        }
        let refused = store.write("paper", &markdown(2, "new"), true, |_| Ok(())).unwrap_err();
        assert_eq!(refused.error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(store.read("paper").unwrap().content.body, b"paper");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn the_document_limit_is_inclusive_and_text_must_be_utf8() {
        let mut content = markdown(1, "").content;
        content.body.resize(MAX_BODY, b'a');
        assert!(validate(&content).is_ok());
        content.body.push(b'a');
        assert!(validate(&content).is_err());
        content.body.pop();
        content.body[0] = 0xff;
        assert!(validate(&content).is_err());
    }

    #[test]
    fn a_url_canvas_holds_one_http_or_https_url() {
        let url = |body: &[u8]| proto::CanvasDocument {
            kind: proto::CanvasKind::Url.into(),
            body: body.to_vec(),
            ..Default::default()
        };
        assert!(validate(&url(b"https://example.com/a?b=1")).is_ok());
        assert!(validate(&url(b"http://localhost:3000")).is_ok());
        let long = format!("https://example.com/{}", "a".repeat(8192));
        for body in [
            &b"ftp://example.com/"[..],
            b"file:///etc/hosts",
            b"https://user:word@example.com/",
            b"https://example.com/\xff",
            b"",
            long.as_bytes(),
        ] {
            let refusal = validate(&url(body)).unwrap_err();
            assert!(
                refusal.starts_with("a URL canvas takes an http:// or https:// URL"),
                "{refusal}"
            );
        }
        let typed =
            proto::CanvasDocument { image_type: "image/png".into(), ..url(b"https://a.example/") };
        assert_eq!(validate(&typed).unwrap_err(), "a URL canvas has no image type");
    }

    #[test]
    fn image_kinds_are_checked_against_the_file_bytes() {
        let png_pixel = include_bytes!("../tests/fixtures/canvas/pixel.png").to_vec();
        let gif_pixel = include_bytes!("../tests/fixtures/canvas/pixel.gif").to_vec();
        let jpeg_pixel = include_bytes!("../tests/fixtures/canvas/pixel.jpeg").to_vec();
        let webp_pixel = include_bytes!("../tests/fixtures/canvas/pixel.webp").to_vec();
        let svg = "\u{feff}<?xml version=\"1.0\"?><!--document--><!DOCTYPE svg [<!-- ] --> <!ENTITY x \"a>b\">]><svg/>";
        for (kind, body) in [
            ("image/png", png_pixel),
            ("image/gif", gif_pixel),
            ("image/jpeg", jpeg_pixel),
            ("image/webp", webp_pixel),
            ("image/svg+xml", svg.as_bytes().to_vec()),
        ] {
            let document = proto::CanvasDocument {
                kind: proto::CanvasKind::Image.into(),
                body,
                image_type: kind.to_string(),
                title: String::new(),
                daemon: String::new(),
            };
            assert!(validate(&document).is_ok(), "{kind}");
            let mut mislabeled = document.clone();
            mislabeled.image_type =
                if kind == "image/png" { "image/gif" } else { "image/png" }.to_string();
            assert!(validate(&mislabeled).is_err());
            assert!(!image_is(kind, b"<html><!--<svg/>--></html>"));
        }
        assert!(!image_is("image/png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0IEND\xaeB\x60\x82"));
        assert!(!image_is("image/jpeg", b"\xff\xd8\xff\xe0\0\x04JF\xff\xd9"));
        assert!(!image_is("image/gif", b"GIF89a\x01\0\x01\0\0\0\0;"));
        assert!(!image_is("image/webp", b"RIFF\x0c\0\0\0WEBPVP8L\xff\0\0\0"));
        assert!(!image_is("image/svg+xml", b"<svg-fragment/>"));
        assert!(!image_is("image/svg+xml", b"<!-- <svg/>"));
        assert!(!image_is("image/svg+xml", b"<!DOCTYPE svg [><svg/>"));
    }
}
