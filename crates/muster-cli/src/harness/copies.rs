//! What the last check of each harness's copy of its adapter found, kept so that reading a window
//! can say a copy differs without running anything: only `install` and `refresh` run a `differs`
//! helper, and each writes down its answer here.
//!
//! One file per harness, `<muster home>/state/adapter-copies/<id>.json`, replaced whole, so two
//! commands checking two harnesses never write the same file. Each answer carries a fingerprint
//! of the harness directory it was given for: when the directory changes, as it does when Muster
//! is updated, the answer no longer says anything about the copy, and a window says so rather
//! than repeating it.
//!
//! The record also holds the grant for refreshing at launch: the harness directory whose helpers
//! a person last ran for this harness while a copy was installed (Fencil:
//! `adapter-refresh-at-launch`). Launch runs only that directory's helpers, so a directory that
//! appears later, synced or shadowing, is never run unasked.

use std::path::{Path, PathBuf};

use muster_core::diagnostics::clock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a `differs` helper said of the copy a harness keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Copy {
    Matches,
    Differs,
    /// The harness keeps no copy: the adapter is not installed.
    None,
}

/// One harness's last check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub harness: String,
    /// What a person calls it: "Antigravity".
    pub name: String,
    pub directory: PathBuf,
    pub copy: Copy,
    pub fingerprint: String,
    pub checked_at_ms: i64,
    /// When a refresh last changed the copy: sessions started before then run the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_at_ms: Option<i64>,
    /// The harness directory whose helpers launch may run for this harness: the one a person's
    /// own install or refresh last ran them from while a copy was installed, with every link on
    /// its path followed, so a link pointed elsewhere later no longer matches it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_directory: Option<PathBuf>,
}

/// Who ran the check being written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// A person's own `install` or `refresh`: what grants launch the directory's helpers.
    Person,
    /// The refresh the app runs at launch, which grants nothing.
    Launch,
}

/// What a window says about one harness's copy, from its last check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub harness: String,
    pub warning: String,
    /// `differs`, or `unchecked` when the directory changed since the copy was checked.
    pub state: &'static str,
}

fn directory(home: &Path) -> PathBuf {
    home.join("state/adapter-copies")
}

/// Writes down what a check of `harness`'s copy found. A refresh that changed the copy says
/// `refreshed`; otherwise the time of the last one is kept. A person's check that finds a copy
/// grants launch this directory's helpers; any other keeps the grant there was.
pub(crate) fn record(
    home: &Path,
    harness: &str,
    name: &str,
    harness_directory: &Path,
    copy: Copy,
    refreshed: bool,
    by: By,
) -> std::io::Result<()> {
    let now_ms = clock::wall_clock_millis();
    let earlier = read(home, harness);
    let refreshed_at_ms = if refreshed {
        Some(now_ms)
    } else {
        earlier.as_ref().and_then(|earlier| earlier.refreshed_at_ms)
    };
    let granted_directory = if by == By::Person && copy != Copy::None {
        Some(harness_directory.canonicalize()?)
    } else {
        earlier.and_then(|earlier| earlier.granted_directory)
    };
    let checked = Record {
        harness: harness.to_string(),
        name: name.to_string(),
        directory: harness_directory.to_path_buf(),
        copy,
        fingerprint: fingerprint(harness_directory)?,
        checked_at_ms: now_ms,
        refreshed_at_ms,
        granted_directory,
    };
    let folder = directory(home);
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{harness}.json"));
    let partial = folder.join(format!(".{harness}.json.{}", std::process::id()));
    std::fs::write(&partial, serde_json::to_vec_pretty(&checked)?)?;
    std::fs::rename(&partial, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })
}

/// The last check of `harness`'s copy, if one was written down and can be read.
pub(crate) fn read(home: &Path, harness: &str) -> Option<Record> {
    let text = std::fs::read(directory(home).join(format!("{harness}.json"))).ok()?;
    serde_json::from_slice(&text).ok()
}

/// What a window says of every copy checked on this machine: each that differed when it was
/// checked, and each whose harness directory has changed since a check found it matching.
/// `in_use` says which directory Muster loads for a harness now: when that is another than the
/// one checked, as when a person's own directory comes to shadow the shipped one, the check no
/// longer says anything about it.
pub(crate) fn stale(home: &Path, in_use: impl Fn(&str) -> Option<PathBuf>) -> Vec<Stale> {
    let Ok(entries) = std::fs::read_dir(directory(home)) else { return Vec::new() };
    let mut checks: Vec<Record> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| !name.starts_with('.'))
                && entry.path().extension().is_some_and(|extension| extension == "json")
        })
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .collect();
    checks.sort_by(|a, b| a.harness.cmp(&b.harness));
    checks
        .into_iter()
        .filter_map(|checked| {
            let directory = in_use(&checked.harness)?;
            let refresh = format!("muster harness refresh {}", checked.harness);
            let unchecked = || {
                (
                    "unchecked",
                    format!(
                        "{}'s adapter changed since its copy was checked: {refresh}",
                        checked.name
                    ),
                )
            };
            let (state, warning) = match checked.copy {
                Copy::None => return None,
                _ if directory != checked.directory => unchecked(),
                Copy::Differs => (
                    "differs",
                    format!(
                        "{}'s copy of Muster's adapter differs from this Muster's: {refresh}",
                        checked.name
                    ),
                ),
                Copy::Matches
                    if fingerprint(&checked.directory)
                        .is_ok_and(|now| now != checked.fingerprint) =>
                {
                    unchecked()
                }
                Copy::Matches => return None,
            };
            Some(Stale { harness: checked.harness, warning, state })
        })
        .collect()
}

/// A digest of every regular file under `root`, by its path inside it and its bytes.
pub(crate) fn fingerprint(root: &Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    collect(root, Path::new(""), &mut files)?;
    files.sort();
    let mut digest = Sha256::new();
    for (relative, length) in files {
        digest.update(relative.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(length.to_le_bytes());
        std::io::copy(&mut std::fs::File::open(root.join(&relative))?, &mut digest)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Regular files only, so that reading a window never opens a pipe or a device and waits on it.
/// A link to a file is followed, as the loader follows one; a link to a directory is not, since
/// it may lead anywhere and a window reads this every time.
fn collect(root: &Path, relative: &Path, found: &mut Vec<(PathBuf, u64)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            collect(root, &path, found)?;
            continue;
        }
        let Ok(metadata) = std::fs::metadata(entry.path()) else { continue };
        if metadata.is_file() {
            found.push((path, metadata.len()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let root =
                std::env::temp_dir().join(format!("muster-copies-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("home")).unwrap();
            std::fs::create_dir_all(root.join("sprocket/plugin")).unwrap();
            std::fs::write(root.join("sprocket/plugin/hooks.json"), "{}").unwrap();
            Scratch(root)
        }

        fn home(&self) -> PathBuf {
            self.0.join("home")
        }

        fn harness(&self) -> PathBuf {
            self.0.join("sprocket")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_copy_that_differed_when_checked_is_said_to_differ() {
        let scratch = Scratch::new("differs");
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Differs,
            false,
            By::Person,
        )
        .unwrap();
        let stale = stale(&scratch.home(), |_| Some(scratch.harness()));
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].state, "differs");
        assert_eq!(
            stale[0].warning,
            "Sprocket's copy of Muster's adapter differs from this Muster's: muster harness \
             refresh sprocket"
        );
    }

    #[test]
    fn a_matching_copy_is_unchecked_once_its_directory_changes() {
        let scratch = Scratch::new("unchecked");
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Matches,
            false,
            By::Person,
        )
        .unwrap();
        assert!(stale(&scratch.home(), |_| Some(scratch.harness())).is_empty());
        std::fs::write(scratch.harness().join("plugin/hooks.json"), "{\"new\": 1}").unwrap();
        let stale = stale(&scratch.home(), |_| Some(scratch.harness()));
        assert_eq!(stale[0].state, "unchecked", "{stale:?}");
        assert!(stale[0].warning.contains("changed since its copy was checked"));
    }

    #[test]
    fn no_copy_or_no_directory_says_nothing() {
        let scratch = Scratch::new("none");
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::None,
            false,
            By::Person,
        )
        .unwrap();
        std::fs::write(scratch.harness().join("plugin/hooks.json"), "changed").unwrap();
        assert!(stale(&scratch.home(), |_| Some(scratch.harness())).is_empty());
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Matches,
            false,
            By::Person,
        )
        .unwrap();
        std::fs::remove_dir_all(scratch.harness()).unwrap();
        assert!(stale(&scratch.home(), |_| Some(scratch.harness())).is_empty());
    }

    #[test]
    fn a_check_of_another_directory_than_the_one_in_use_is_unchecked() {
        let scratch = Scratch::new("moved");
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Matches,
            false,
            By::Person,
        )
        .unwrap();
        let elsewhere = scratch.0.join("own/sprocket");
        let stale = stale(&scratch.home(), |_| Some(elsewhere.clone()));
        assert_eq!(stale[0].state, "unchecked", "{stale:?}");
        assert!(super::stale(&scratch.home(), |_| None).is_empty(), "no directory in use");
    }

    #[test]
    fn only_regular_files_count_toward_a_fingerprint() {
        let scratch = Scratch::new("special");
        let before = fingerprint(&scratch.harness()).unwrap();
        let fifo = scratch.harness().join("plugin/pipe");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        std::os::unix::fs::symlink(&scratch.0, scratch.harness().join("everything")).unwrap();
        assert_eq!(fingerprint(&scratch.harness()).unwrap(), before, "and it returned");
    }

    /// A person's check with a copy installed grants launch the directory it ran from; a check
    /// at launch, or one finding no copy, keeps the grant there was.
    #[test]
    fn only_a_person_s_check_of_an_installed_copy_grants_its_directory() {
        let scratch = Scratch::new("granted");
        let home = scratch.home();
        let granted = |home: &Path| read(home, "sprocket").unwrap().granted_directory;
        record(&home, "sprocket", "Sprocket", &scratch.harness(), Copy::Differs, false, By::Launch)
            .unwrap();
        assert_eq!(granted(&home), None, "launch grants nothing");
        record(&home, "sprocket", "Sprocket", &scratch.harness(), Copy::None, false, By::Person)
            .unwrap();
        assert_eq!(granted(&home), None, "a person's check of no copy grants nothing");
        record(&home, "sprocket", "Sprocket", &scratch.harness(), Copy::Matches, false, By::Person)
            .unwrap();
        let resolved = scratch.harness().canonicalize().unwrap();
        assert_eq!(granted(&home), Some(resolved.clone()));

        let elsewhere = scratch.0.join("own/sprocket");
        std::fs::create_dir_all(&elsewhere).unwrap();
        record(&home, "sprocket", "Sprocket", &elsewhere, Copy::Differs, false, By::Launch)
            .unwrap();
        record(&home, "sprocket", "Sprocket", &elsewhere, Copy::None, false, By::Person).unwrap();
        assert_eq!(granted(&home), Some(resolved), "the earlier grant is kept");
    }

    #[test]
    fn a_later_check_keeps_the_time_of_the_last_refresh() {
        let scratch = Scratch::new("refreshed");
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Matches,
            true,
            By::Person,
        )
        .unwrap();
        let refreshed = read(&scratch.home(), "sprocket").unwrap().refreshed_at_ms;
        assert!(refreshed.is_some());
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            Copy::Matches,
            false,
            By::Person,
        )
        .unwrap();
        assert_eq!(read(&scratch.home(), "sprocket").unwrap().refreshed_at_ms, refreshed);
    }
}
