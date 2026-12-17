//! Where the message service's state lives on disk: beside the socket, in a directory named for
//! it, holding one append-only log per group and one file for everything else (MIP-4, section
//! 12; Fencil: messaging-log-persistence-and-privacy). Both are readable by this user only, since a
//! log holds whatever agents wrote. A deleted
//! group's log is replaced by one line saying the last number it issued, which a group made again
//! under the name numbers on from and appends after.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_msg::{Entry, Log, Operated, Saved, Store};

use crate::persist;

/// The state file's format. A daemon refuses a newer one rather than dropping what it cannot
/// read, as it does for its tabs.
const VERSION: u32 = 1;

/// The line a deleted group's log is replaced by.
#[derive(Serialize, Deserialize)]
struct Retired {
    deleted_after: u64,
    /// Posts programs made in the group under operation ids still remembered, which the log
    /// that held them no longer does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    operated: Vec<Operated>,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    version: u32,
    #[serde(flatten)]
    saved: Saved,
}

#[derive(Debug, Clone)]
pub(crate) struct Files {
    directory: PathBuf,
    /// A handoff is under way and the new daemon reads these files, so nothing is written.
    frozen: bool,
}

/// What a daemon found in its message store.
pub(crate) struct Found {
    pub(crate) saved: Saved,
    pub(crate) logs: BTreeMap<String, Log>,
}

impl Files {
    pub(crate) fn beside(socket: &Path) -> Files {
        Files { directory: socket.with_extension("msg"), frozen: false }
    }

    /// Stops every write while a handoff is under way, or allows them again once it failed. The
    /// requests that change messages are refused during a handoff too, but a change can reach
    /// the store by other ways, such as an agent going idle or a linked daemon introducing
    /// itself, and one written after the new daemon read the store would overwrite what it went
    /// on to write.
    pub(crate) fn freeze(&mut self, frozen: bool) {
        self.frozen = frozen;
    }

    fn writable(&self, what: &str) -> Result<(), String> {
        if !self.frozen {
            return Ok(());
        }
        log::info(
            "msg.store.frozen",
            fields! {
                "refused" => what,
                "why" => "this daemon is handing over to a newer one, which reads the message \
                          store",
                "impact" => "the change is not kept: the new daemon serves from what it read, and \
                             if the handoff fails this daemon reads the store back and takes \
                             changes again",
            },
        );
        Err(format!(
            "the message store at {} is not written while this daemon hands over to a newer one; \
             ask again once it serves",
            self.directory.display()
        ))
    }

    /// Where the store keeps its files.
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn state(&self) -> PathBuf {
        self.directory.join("state.json")
    }

    fn logs(&self) -> PathBuf {
        self.directory.join("groups")
    }

    fn log_of(&self, group: &str) -> PathBuf {
        self.logs().join(format!("{group}.log"))
    }

    fn ensure_directories(&self) -> std::io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(self.logs())
    }

    /// Everything kept, or nothing where nothing was. A file that cannot be read costs what it
    /// held, never the rest: a log is logged and left in place, and a state file this daemon
    /// cannot use is moved aside, since the next save would otherwise replace it.
    pub(crate) fn load(&self) -> Found {
        let saved = match std::fs::read(self.state()) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(error) => self.set_aside(Unusable::Unreadable, &error.to_string()),
            Ok(bytes) => match version_of(&bytes) {
                Some(version) if version > VERSION => self.set_aside(
                    Unusable::Newer,
                    &format!("it is version {version}, newer than this daemon's {VERSION}"),
                ),
                _ => match serde_json::from_slice::<Kept>(&bytes) {
                    Ok(kept) => kept.saved,
                    Err(error) => self.set_aside(Unusable::Corrupt, &error.to_string()),
                },
            },
        };
        let mut logs = BTreeMap::new();
        let Ok(files) = std::fs::read_dir(self.logs()) else {
            return Found { saved, logs };
        };
        for file in files.filter_map(Result::ok) {
            let path = file.path();
            if path.extension().is_none_or(|extension| extension != "log") {
                continue;
            }
            let Some(group) = path.file_stem().map(|stem| stem.to_string_lossy().into_owned())
            else {
                continue;
            };
            mend(&path);
            logs.insert(group, read_log(&path));
        }
        Found { saved, logs }
    }
}

/// Why a state file could not be used.
#[derive(Debug, Clone, Copy)]
enum Unusable {
    /// It could not be read at all.
    Unreadable,
    /// It is not a state any daemon writes: damaged, or edited.
    Corrupt,
    /// A newer daemon wrote it.
    Newer,
}

impl Unusable {
    /// What the file is renamed for, as `state.json.<tag>-<seconds>`.
    fn tag(self) -> &'static str {
        match self {
            Unusable::Unreadable => "unreadable",
            Unusable::Corrupt => "corrupt",
            Unusable::Newer => "newer",
        }
    }
}

impl Files {
    /// Moves a state file this daemon cannot use aside, where a person or a newer daemon can still
    /// read it, and starts from nothing.
    fn set_aside(&self, why: Unusable, error: &str) -> Saved {
        let state = self.state();
        let (impact, check) = match why {
            Unusable::Newer => (
                "this daemon starts its messages over: no participant has read anything, and \
                 groups, members, policies and pauses come back from the group logs; the newer \
                 daemon's file is kept where it was moved",
                "move the file back as state.json before running the newer daemon again",
            ),
            Unusable::Unreadable | Unusable::Corrupt => (
                "every participant's read cursors and wakes start over, so everything in its \
                 groups reads unread again; groups, members, policies and pauses come back from \
                 the group logs",
                "whether the machine lost power or something other than the daemon wrote the \
                 file; the moved file holds whatever it had",
            ),
        };
        match persist::move_aside(&state, why.tag()) {
            Ok(aside) => log::error(
                "msg.store.state_set_aside",
                fields! {
                    "file" => state.display(),
                    "moved_to" => aside.display(),
                    "error" => error,
                    "impact" => impact,
                    "check" => check,
                },
            ),
            Err(moving) => log::error(
                "msg.store.state_set_aside",
                fields! {
                    "file" => state.display(),
                    "error" => error,
                    "moving" => moving,
                    "impact" => format!("{impact}; it could not be moved aside, so the next \
                                         save replaces it"),
                    "check" => "the permissions on the file and its directory",
                },
            ),
        }
        Saved::default()
    }
}

/// The version a state file says it is, read on its own: a newer daemon's file may not parse as
/// this one's, and must still be told apart from a damaged one.
fn version_of(bytes: &[u8]) -> Option<u32> {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    serde_json::from_slice::<Versioned>(bytes).ok().map(|versioned| versioned.version)
}

impl Store for Files {
    /// One line per entry, synced before the post is answered: a message the daemon said it
    /// took survives the machine going down right after.
    fn append(&mut self, group: &str, entries: &[Entry]) -> Result<(), String> {
        self.writable("append")?;
        let describe = |error: std::io::Error| format!("{}: {error}", self.log_of(group).display());
        self.ensure_directories().map_err(describe)?;
        let mut lines = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut lines, entry).map_err(|error| error.to_string())?;
            lines.push(b'\n');
        }
        // A crash partway through an append keeps the lines that were whole.
        if entries.len() > 1 {
            let mut whole = match std::fs::read(self.log_of(group)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                read => read.map_err(describe)?,
            };
            whole.extend(lines);
            persist::replace(&self.log_of(group), &whole).map_err(describe)?;
            // The entries are in the log by now, so failing here would have the caller undo what
            // the next daemon reads back.
            if let Err(error) = std::fs::File::open(self.logs()).and_then(|logs| logs.sync_all()) {
                log::warn(
                    "msg.store.unsynced",
                    fields! {
                        "group" => group,
                        "error" => error,
                        "impact" => "the post is kept, and a power loss in the next moments could \
                                     still lose it",
                        "check" => "the disk the message store is on",
                    },
                );
            }
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.log_of(group))
            .map_err(describe)?;
        let before = file.metadata().map_err(describe)?.len();
        let written = file.write_all(&lines).and_then(|()| file.sync_data());
        if let Err(error) = written {
            // A fragment left here would join the next entry's line, and cost it too.
            let _ = file.set_len(before);
            return Err(describe(error));
        }
        Ok(())
    }

    fn save(&mut self, saved: &Saved) -> Result<(), String> {
        self.writable("save")?;
        let describe = |error: std::io::Error| format!("{}: {error}", self.state().display());
        self.ensure_directories().map_err(describe)?;
        let kept = Kept { version: VERSION, saved: saved.clone() };
        let bytes = serde_json::to_vec_pretty(&kept).map_err(|error| error.to_string())?;
        persist::replace(&self.state(), &bytes).map_err(describe)
    }

    /// [`Store::save`], with the directory synced after the rename as well.
    fn save_durably(&mut self, saved: &Saved) -> Result<(), String> {
        self.writable("save_durably")?;
        let describe = |error: std::io::Error| format!("{}: {error}", self.state().display());
        self.ensure_directories().map_err(describe)?;
        let kept = Kept { version: VERSION, saved: saved.clone() };
        let bytes = serde_json::to_vec_pretty(&kept).map_err(|error| error.to_string())?;
        persist::write(&self.state(), &bytes).map_err(describe)
    }

    /// Replaced whole, so the file holds the old log or the line, never part of either.
    fn retire(&mut self, group: &str, last: u64, operated: &[Operated]) -> Result<(), String> {
        self.writable("retire")?;
        let describe = |error: std::io::Error| format!("{}: {error}", self.log_of(group).display());
        let retired = Retired { deleted_after: last, operated: operated.to_vec() };
        let mut line = serde_json::to_vec(&retired).map_err(|error| error.to_string())?;
        line.push(b'\n');
        persist::replace(&self.log_of(group), &line).map_err(describe)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        self.writable("rename")?;
        match std::fs::rename(self.log_of(from), self.log_of(to)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {error}", self.log_of(from).display()))
            }
            _ => Ok(()),
        }
    }
}

/// Cuts a log back to its last complete line. A last line with no newline is what a crash during
/// an append leaves - a post that was never answered - and the next append would otherwise be
/// written onto the end of it.
fn mend(path: &Path) {
    let Ok(bytes) = std::fs::read(path) else { return };
    if bytes.last().is_none_or(|last| *last == b'\n') {
        return;
    }
    let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    let cut = OpenOptions::new().write(true).open(path).and_then(|file| {
        file.set_len(whole as u64)?;
        file.sync_data()
    });
    match cut {
        Ok(()) => log::warn(
            "msg.store.torn_line_dropped",
            fields! {
                "file" => path.display(),
                "bytes" => bytes.len() - whole,
                "impact" => "none: it was a post the daemon never answered, because it went \
                             down while writing it",
                "check" => "whether the daemon or the machine went down around then",
            },
        ),
        Err(error) => unreadable(path, &format!("its torn last line could not be cut: {error}")),
    }
}

/// A group's log. A line that does not parse is skipped and logged: the last one is what a crash
/// mid-append leaves, and anything else is damage that should not cost the rest.
fn read_log(path: &Path) -> Log {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            unreadable(path, &error.to_string());
            return Log::default();
        }
    };
    let mut kept = Log::default();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(retired) = serde_json::from_str::<Retired>(line) {
            let Retired { deleted_after: after, operated } = retired;
            kept = Log { after, entries: Vec::new(), operated };
            continue;
        }
        match serde_json::from_str::<Entry>(line) {
            Ok(entry) => kept.entries.push(entry),
            Err(error) => log::warn(
                "msg.store.line_skipped",
                fields! {
                    "file" => path.display(),
                    "line" => number + 1,
                    "error" => error,
                    "impact" => "that entry is missing from the group's log and from every read",
                    "check" => "a last line cut short is what a crash during a post leaves; \
                                a line anywhere else means the file was edited or damaged",
                },
            ),
        }
    }
    kept
}

fn unreadable(path: &Path, error: &str) {
    log::error(
        "msg.store.unreadable",
        fields! {
            "file" => path.display(),
            "error" => error,
            "impact" => "the daemon starts without what the file held: the group's log, or part \
                         of it",
            "check" => "the file's permissions and contents; it is left where it is",
        },
    );
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use zeno_msg::What;

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("zeno-msg-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path.join("daemon.sock")
    }

    fn message(seq: u64, body: &str) -> Entry {
        Entry {
            seq,
            at_ms: seq,
            what: What::Message {
                author: "a".to_string(),
                to: Vec::new(),
                body: body.to_string(),
                delivery: zeno_msg::PostedDelivery::default(),
                no_reply: false,
                answers: Vec::new(),
                recommended: None,
                answering: None,
                via: None,
                operation: None,
                via_plugin: None,
                via_pane: None,
                raised: None,
                about_pane: None,
                helpers_of: None,
                author_kind: None,
            },
        }
    }

    #[test]
    fn what_was_appended_and_saved_is_what_loads() {
        let socket = scratch("round-trip");
        let mut files = Files::beside(&socket);
        files.append("g", &[message(1, "one")]).unwrap();
        files.append("g", &[message(2, "and"), message(3, "more")]).unwrap();
        files.append("a+b", &[message(1, "two"), message(2, "at once")]).unwrap();
        let saved = Saved::default();
        files.save(&saved).unwrap();

        let found = Files::beside(&socket).load();
        assert_eq!(
            found.logs["g"].entries,
            [message(1, "one"), message(2, "and"), message(3, "more")]
        );
        assert_eq!(found.logs["a+b"].entries, [message(1, "two"), message(2, "at once")]);
        assert_eq!(found.saved, saved);
        let mode = std::fs::metadata(socket.with_extension("msg")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_line_cut_short_by_a_crash_costs_only_itself() {
        let socket = scratch("torn");
        let mut files = Files::beside(&socket);
        files.append("g", &[message(1, "kept")]).unwrap();
        let mut file = OpenOptions::new().append(true).open(files.log_of("g")).unwrap();
        file.write_all(b"{\"seq\":2,\"at_ms\":2,\"kind\":\"mess").unwrap();
        assert_eq!(Files::beside(&socket).load().logs["g"].entries, vec![message(1, "kept")]);
    }

    /// The next post after a crash starts on a line of its own, so the entry the daemon answered
    /// as kept is still there after the restart after that.
    #[test]
    fn an_entry_appended_after_a_torn_line_is_kept() {
        let socket = scratch("torn-then-appended");
        let mut files = Files::beside(&socket);
        files.append("g", &[message(1, "kept")]).unwrap();
        let mut file = OpenOptions::new().append(true).open(files.log_of("g")).unwrap();
        file.write_all(b"{\"seq\":2,\"at_ms\":2,\"kind\":\"mess").unwrap();

        let mut files = Files::beside(&socket);
        assert_eq!(files.load().logs["g"].entries, vec![message(1, "kept")]);
        files.append("g", &[message(2, "answered as kept")]).unwrap();
        assert_eq!(
            Files::beside(&socket).load().logs["g"].entries,
            vec![message(1, "kept"), message(2, "answered as kept")]
        );
    }

    /// A deleted group's log keeps only the last number it issued and the operation ids of the
    /// posts programs made in it, and a group made again under the name appends after it, so a
    /// restart finds the new group numbering on from the old and every id still remembered.
    #[test]
    fn a_retired_log_keeps_its_last_number_and_ids_and_a_new_group_appends_after_it() {
        let socket = scratch("retired");
        let mut files = Files::beside(&socket);
        files.append("g", &[message(1, "gone")]).unwrap();
        files.append("g", &[message(2, "gone too")]).unwrap();
        let operated = vec![Operated {
            client: "lookout".to_string(),
            id: "x".to_string(),
            asked: 7,
            group: "g".to_string(),
            seq: 2,
            at_ms: 2,
        }];
        files.retire("g", 2, &operated).unwrap();
        let retired = Files::beside(&socket).load().logs.remove("g").unwrap();
        assert_eq!(retired, Log { after: 2, entries: Vec::new(), operated: operated.clone() });
        let text = std::fs::read_to_string(files.log_of("g")).unwrap();
        assert!(!text.contains("gone"), "the messages went with the group: {text}");

        files.append("g", &[message(3, "made again")]).unwrap();
        let again = Files::beside(&socket).load().logs.remove("g").unwrap();
        let entries = vec![message(3, "made again")];
        assert_eq!(again, Log { after: 2, entries, operated });
    }

    /// A retired name made again spelled with other letter case takes the old log over, number
    /// and all, under the new spelling, on a file system that ignores case as on one that does
    /// not.
    #[test]
    fn a_retired_log_moves_to_its_name_spelled_another_way() {
        let socket = scratch("renamed");
        let mut files = Files::beside(&socket);
        files.append("Review", &[message(1, "gone")]).unwrap();
        files.retire("Review", 1, &[]).unwrap();
        files.rename("Review", "review").unwrap();
        let mut logs = Files::beside(&socket).load().logs;
        assert_eq!(logs.remove("review"), Some(Log { after: 1, ..Log::default() }));
        assert!(logs.is_empty(), "the old spelling is left behind: {logs:?}");
        files.rename("Gone", "gone").unwrap();
    }

    /// What is in the store's directory beside the state file, named `state.json.<tag>-...`.
    fn set_aside(files: &Files, tag: &str) -> Vec<Vec<u8>> {
        let prefix = format!("state.json.{tag}-");
        std::fs::read_dir(files.directory())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|file| file.file_name().to_string_lossy().starts_with(&prefix))
            .map(|file| std::fs::read(file.path()).unwrap())
            .collect()
    }

    /// Not read, and moved aside for the newer daemon: left in place, this daemon's next save
    /// would replace it.
    #[test]
    fn a_state_file_from_a_newer_daemon_is_moved_aside_not_read() {
        let socket = scratch("newer");
        let files = Files::beside(&socket);
        files.ensure_directories().unwrap();
        // A shape this daemon could not parse, as a newer format may be.
        let newer = br#"{"version":99,"participants":{"renamed":true}}"#;
        std::fs::write(files.state(), newer).unwrap();
        assert_eq!(Files::beside(&socket).load().saved, Saved::default());
        assert!(!files.state().exists());
        assert_eq!(set_aside(&files, "newer"), [newer.to_vec()]);
    }

    /// A state file that does not parse is kept for a person to read, not replaced by the next
    /// save; the group logs still load.
    #[test]
    fn a_damaged_state_file_is_moved_aside_and_the_logs_still_load() {
        let socket = scratch("damaged");
        let mut files = Files::beside(&socket);
        files.append("g", &[message(1, "kept")]).unwrap();
        std::fs::write(files.state(), b"{\"version\":1,\"partici").unwrap();

        let found = Files::beside(&socket).load();
        assert_eq!(found.saved, Saved::default());
        assert_eq!(found.logs["g"].entries, vec![message(1, "kept")]);
        assert_eq!(set_aside(&files, "corrupt"), [b"{\"version\":1,\"partici".to_vec()]);
        files.save(&Saved::default()).unwrap();
        assert_eq!(set_aside(&files, "corrupt").len(), 1, "the save replaced the damaged file");
    }
}
