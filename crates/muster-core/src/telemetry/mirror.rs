//! Copies of other machines' usage records, under this machine's: a directory for each, named as
//! that machine's daemon named itself, holding its files byte for byte.
//!
//! A copy's length is how much of the file has been copied, and its first line says which file it
//! is a copy of. Nothing else is written down, so a crash cannot leave a note that disagrees with
//! the copy.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::GATHERED;
use super::files::{
    Header, Held, Month, delete_before, header_of, oldest_kept_ms, open_to_read, prepare_directory,
};
use crate::names::is_spelled_as_minted;

/// One machine's copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirror {
    /// What the machine's daemon named itself.
    pub machine: String,
    pub directory: PathBuf,
}

/// One machine's copies, for as long as no other thread or process adds to them or clears them.
///
/// Held from reading where a copy ends to adding what its daemon answered. A part that was on its
/// way while the copies were cleared would otherwise bring back records the person deleted.
#[derive(Debug)]
pub struct Locked<'a> {
    mirror: &'a Mirror,
    _directory: File,
}

/// Where the next part of a copy starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    pub offset: u64,
    /// Empty while nothing has been copied.
    pub file_id: String,
    length: u64,
}

/// A part of a file, as the machine that holds it sent it.
#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    pub name: &'a str,
    pub file_id: &'a str,
    /// Whether it starts at the file's beginning and replaces the copy, rather than following it.
    pub reset: bool,
    pub bytes: &'a [u8],
}

impl Mirror {
    /// The copies of `machine`'s files under `app_directory`, where the app keeps its own records.
    /// None for a name no daemon drew for itself, which could be a path or a person's word.
    pub fn of(app_directory: &Path, machine: &str) -> Option<Mirror> {
        is_spelled_as_minted(machine, 'd').then(|| Mirror {
            machine: machine.to_string(),
            directory: app_directory.join(GATHERED).join(machine),
        })
    }

    /// Every machine there are copies from, by name.
    pub fn all(app_directory: &Path) -> io::Result<Vec<Mirror>> {
        let gathered = app_directory.join(GATHERED);
        // Deleting through a link would delete what some other directory holds.
        for directory in [app_directory, &gathered] {
            if fs::symlink_metadata(directory).is_ok_and(|found| found.is_symlink()) {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!("{} is a link", directory.display()),
                ));
            }
        }
        let listed = fs::read_dir(gathered).and_then(Iterator::collect::<io::Result<Vec<_>>>);
        let entries = match listed {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut mirrors: Vec<Mirror> = entries
            .into_iter()
            .filter_map(|entry| Mirror::of(app_directory, entry.file_name().to_str()?))
            .collect();
        mirrors.sort_by(|one, other| one.machine.cmp(&other.machine));
        Ok(mirrors)
    }

    /// Waits for whoever else has them.
    pub fn lock(&self) -> io::Result<Locked<'_>> {
        if let Some(gathered) = self.directory.parent() {
            prepare_directory(gathered)?;
        }
        prepare_directory(&self.directory)?;
        let directory = File::open(&self.directory)?;
        directory.lock()?;
        Ok(Locked { mirror: self, _directory: directory })
    }

    /// Deletes the copies of months that ended before `ts_ms`, or every one, once nothing is
    /// being added to them, and says what went.
    pub fn clear(&self, ts_ms: Option<u64>) -> io::Result<Vec<Held>> {
        let _locked = self.lock()?;
        delete_before(&self.directory, ts_ms)
    }

    /// Deletes the copies of months that ended more than `retain_days` before `now_ms`. Without
    /// waiting, since nothing is being added to those.
    pub fn prune(&self, now_ms: u64, retain_days: u32) -> io::Result<()> {
        delete_before(&self.directory, Some(oldest_kept_ms(now_ms, retain_days))).map(drop)
    }

    /// The name came from another machine, so it is held to the names telemetry files have.
    fn path(&self, name: &str) -> io::Result<PathBuf> {
        match Month::of_file(name) {
            Some(_) => Ok(self.directory.join(name)),
            None => Err(io::Error::new(ErrorKind::InvalidInput, "it is no telemetry file's name")),
        }
    }
}

impl Locked<'_> {
    pub fn cursor(&self, name: &str) -> io::Result<Cursor> {
        let file = match open_to_read(&self.mirror.path(name)?) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Cursor::default()),
            opened => opened?,
        };
        let length = file.metadata()?.len();
        // A copy cut short inside its first line cannot say what it is a copy of.
        Ok(header_of(&file)?.map_or(Cursor { length, ..Cursor::default() }, |header| Cursor {
            offset: length,
            file_id: header.file_id,
            length,
        }))
    }

    /// Adds `part`, which was asked for with `cursor`, to the copy. False when the copy has
    /// changed since, which makes the part the wrong one.
    pub fn add(&self, cursor: &Cursor, part: Part<'_>) -> io::Result<bool> {
        let path = self.mirror.path(part.name)?;
        if part.bytes.is_empty() {
            return Ok(false);
        }
        let from_the_start = part.reset || cursor.offset == 0;
        // Otherwise the copy could never say what it is a copy of, and would be begun again
        // every time.
        if from_the_start && !begins(part) {
            return Err(io::Error::new(ErrorKind::InvalidData, "its first line is no header"));
        }
        let opened = OpenOptions::new()
            .append(true)
            .create(cursor.length == 0)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path);
        let mut file = match opened {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            opened => opened?,
        };
        if file.metadata()?.len() != cursor.length {
            return Ok(false);
        }
        if from_the_start {
            file.set_len(0)?;
        }
        file.write_all(part.bytes)?;
        Ok(true)
    }
}

fn begins(part: Part<'_>) -> bool {
    let line = part.bytes.split_inclusive(|byte| *byte == b'\n').next().unwrap_or_default();
    Header::of_line(line).is_some_and(|header| header.file_id == part.file_id)
}

/// Whether `name` is a telemetry file whose month is still kept.
pub fn is_kept(name: &str, now_ms: u64, retain_days: u32) -> bool {
    Month::of_file(name)
        .is_some_and(|(_, month)| month >= Month::of(oldest_kept_ms(now_ms, retain_days)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::telemetry::tests::{Scratch, at};

    const MACHINE: &str = "d1w3r07bsd";
    const NAME: &str = "daemon-2026-12.jsonl";

    fn file(file_id: &str, rest: &str) -> String {
        format!(
            "{{\"header\":1,\"file_id\":\"{file_id}\",\"role\":\"daemon\",\"install\":\"dev\"}}\n\
             {rest}"
        )
    }

    fn part<'a>(file_id: &'a str, bytes: &'a str) -> Part<'a> {
        Part { name: NAME, file_id, reset: false, bytes: bytes.as_bytes() }
    }

    fn mirror(scratch: &Scratch) -> Mirror {
        Mirror::of(scratch.path(), MACHINE).unwrap()
    }

    fn copy(mirror: &Mirror) -> String {
        fs::read_to_string(mirror.directory.join(NAME)).unwrap()
    }

    #[test]
    fn a_copy_grows_by_what_follows_it_and_only_its_owner_can_read_it() {
        let scratch = Scratch::new("mirror-grows");
        let mirror = mirror(&scratch);
        let start = file("aa", "{}\n");
        assert_eq!(mirror.lock().unwrap().cursor(NAME).unwrap(), Cursor::default());
        assert!(mirror.lock().unwrap().add(&Cursor::default(), part("aa", &start)).unwrap());

        let cursor = mirror.lock().unwrap().cursor(NAME).unwrap();
        assert_eq!((cursor.offset, cursor.file_id.as_str()), (start.len() as u64, "aa"));
        assert!(mirror.lock().unwrap().add(&cursor, part("aa", "[]\n")).unwrap());
        assert_eq!(copy(&mirror), format!("{start}[]\n"));

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let gathered = scratch.path().join(GATHERED);
        assert_eq!((mode(&gathered), mode(&mirror.directory)), (0o700, 0o700));
        assert_eq!(mode(&mirror.directory.join(NAME)), 0o600);
        assert_eq!(Mirror::all(scratch.path()).unwrap(), [mirror]);
    }

    #[test]
    fn a_copy_cut_short_goes_on_from_the_byte_it_ends_at() {
        let scratch = Scratch::new("mirror-cut-short");
        let mirror = mirror(&scratch);
        let whole = file("aa", "{\"v\":1}\n{\"v\":2}\n");
        mirror
            .lock()
            .unwrap()
            .add(&Cursor::default(), part("aa", &whole[..whole.len() - 4]))
            .unwrap();
        let cursor = mirror.lock().unwrap().cursor(NAME).unwrap();
        let at = usize::try_from(cursor.offset).unwrap();
        assert!(mirror.lock().unwrap().add(&cursor, part("aa", &whole[at..])).unwrap());
        assert_eq!(copy(&mirror), whole);
    }

    #[test]
    fn a_copy_cut_short_in_its_first_line_is_begun_again() {
        let scratch = Scratch::new("mirror-no-header");
        let mirror = mirror(&scratch);
        fs::create_dir_all(&mirror.directory).unwrap();
        fs::write(mirror.directory.join(NAME), "{\"header\":1,\"fi").unwrap();
        let cursor = mirror.lock().unwrap().cursor(NAME).unwrap();
        assert_eq!((cursor.offset, cursor.file_id.as_str()), (0, ""));
        let whole = file("aa", "{}\n");
        assert!(mirror.lock().unwrap().add(&cursor, part("aa", &whole)).unwrap());
        assert_eq!(copy(&mirror), whole);
    }

    #[test]
    fn a_file_begun_again_replaces_its_copy() {
        let scratch = Scratch::new("mirror-reset");
        let mirror = mirror(&scratch);
        mirror
            .lock()
            .unwrap()
            .add(&Cursor::default(), part("aa", &file("aa", "{}\n{}\n")))
            .unwrap();
        let cursor = mirror.lock().unwrap().cursor(NAME).unwrap();
        let begun_again = file("bb", "[]\n");
        assert!(
            mirror
                .lock()
                .unwrap()
                .add(&cursor, Part { reset: true, ..part("bb", &begun_again) })
                .unwrap()
        );
        assert_eq!(copy(&mirror), begun_again);
    }

    #[test]
    fn a_part_for_a_copy_that_has_changed_is_not_added() {
        let scratch = Scratch::new("mirror-changed");
        let mirror = mirror(&scratch);
        let start = file("aa", "");
        let nothing_yet = mirror.lock().unwrap().cursor(NAME).unwrap();
        mirror.lock().unwrap().add(&nothing_yet, part("aa", &start)).unwrap();
        assert!(
            !mirror.lock().unwrap().add(&nothing_yet, part("aa", &start)).unwrap(),
            "another thread was first"
        );
        assert_eq!(copy(&mirror), start);

        let cursor = mirror.lock().unwrap().cursor(NAME).unwrap();
        fs::remove_file(mirror.directory.join(NAME)).unwrap();
        assert!(
            !mirror.lock().unwrap().add(&cursor, part("aa", "{}\n")).unwrap(),
            "the copy was deleted"
        );
        assert!(!mirror.directory.join(NAME).exists());
    }

    #[test]
    fn clearing_waits_for_a_part_on_its_way_and_takes_it_too() {
        let scratch = Scratch::new("mirror-clear");
        let mirror = mirror(&scratch);
        let locked = mirror.lock().unwrap();
        let cursor = locked.cursor(NAME).unwrap();
        std::thread::scope(|scope| {
            let cleared = scope.spawn(|| mirror.clear(None).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(locked.add(&cursor, part("aa", &file("aa", "{}\n"))).unwrap());
            drop(locked);
            assert_eq!(cleared.join().unwrap().len(), 1);
        });
        assert!(super::super::held(&mirror.directory).unwrap().is_empty());
    }

    #[test]
    fn copies_behind_a_link_are_refused_rather_than_deleted() {
        let scratch = Scratch::new("mirror-link");
        let elsewhere = scratch.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join(GATHERED).join(MACHINE)).unwrap();
        let app = scratch.path().join("app");
        fs::create_dir(&app).unwrap();
        std::os::unix::fs::symlink(elsewhere.join(GATHERED), app.join(GATHERED)).unwrap();
        let linked = scratch.path().join("linked");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        for through_a_link in [&app, &linked] {
            assert!(Mirror::all(through_a_link).is_err(), "{}", through_a_link.display());
        }
        assert!(Mirror::of(&app, MACHINE).unwrap().lock().is_err());
        assert_eq!(Mirror::all(&elsewhere).unwrap().len(), 1);
    }

    #[test]
    fn a_start_with_no_header_of_its_own_is_refused() {
        let scratch = Scratch::new("mirror-headless");
        let mirror = mirror(&scratch);
        let other = file("bb", "{}\n");
        for bytes in ["{}\n", &other] {
            let refused =
                mirror.lock().unwrap().add(&Cursor::default(), part("aa", bytes)).unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::InvalidData);
        }
        assert!(super::super::held(&mirror.directory).unwrap().is_empty());
    }

    #[test]
    fn a_machine_or_a_file_is_only_ever_called_what_muster_calls_one() {
        let scratch = Scratch::new("mirror-names");
        for machine in ["devenv", "", "..", "d1w3r07bs/", "d1w3r07bsdd", "../d1w3r07bsd"] {
            assert_eq!(Mirror::of(scratch.path(), machine), None, "{machine:?}");
        }
        let mirror = mirror(&scratch);
        let escaping = format!("../{NAME}");
        for name in [escaping.as_str(), "disabled", "", "notes.jsonl"] {
            assert!(mirror.lock().unwrap().cursor(name).is_err(), "{name:?}");
            let bytes = file("aa", "");
            assert!(
                mirror
                    .lock()
                    .unwrap()
                    .add(&Cursor::default(), Part { name, ..part("aa", &bytes) })
                    .is_err()
            );
        }
        fs::create_dir_all(scratch.path().join(GATHERED).join("devenv")).unwrap();
        assert_eq!(Mirror::all(scratch.path()).unwrap(), [mirror]);
    }

    #[test]
    fn a_month_is_wanted_and_kept_for_as_long_as_this_machine_keeps_its_own() {
        let now = at(2026, 12, 13);
        assert!(is_kept("daemon-2026-11.jsonl", now, 13));
        assert!(!is_kept("daemon-2026-11.jsonl", now, 12));
        assert!(!is_kept("../daemon-2026-12.jsonl", now, 365));

        let scratch = Scratch::new("mirror-prune");
        let mirror = mirror(&scratch);
        fs::create_dir_all(&mirror.directory).unwrap();
        for name in ["daemon-2026-11.jsonl", NAME] {
            fs::write(mirror.directory.join(name), "x").unwrap();
        }
        mirror.prune(now, 13).unwrap();
        assert_eq!(super::super::held(&mirror.directory).unwrap().len(), 2);
        mirror.prune(now, 12).unwrap();
        assert_eq!(super::super::held(&mirror.directory).unwrap().len(), 1);
    }
}
