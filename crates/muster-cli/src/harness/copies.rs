//! What the last check of each harness's copy of its adapter found, kept so that reading a window
//! can say a copy differs without running anything: only `install` and `refresh` run a `differs`
//! helper, and each writes down its answer here.
//!
//! One file per harness, `<muster home>/state/adapter-copies/<id>.json`, replaced whole, so two
//! commands checking two harnesses never write the same file. Each answer carries the revision of
//! the harness directory it was given for ([`muster_adapters::directory::revision`]): when the
//! directory changes, as it does when Muster is updated, the answer no longer says anything about
//! the copy, and a window says so rather than repeating it. The window reads no directory to know:
//! the daemon publishes the revision of each adapter it loaded, and that is what the answer is
//! compared with (Fencil: `adapter-copy-check-cache`).
//!
//! The record also holds the grant for refreshing at launch: the harness directory whose helpers
//! a person last ran for this harness while a copy was installed (Fencil:
//! `adapter-refresh-at-launch`). Launch runs only that directory's helpers, so a directory that
//! appears later, synced or shadowing, is never run unasked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muster_adapters::directory::revision;
use muster_core::diagnostics::clock;
use serde::{Deserialize, Serialize};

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
    /// The directory's revision when it was checked.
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

/// The adapter a daemon loaded for a harness that keeps a copy of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Published {
    pub directory: PathBuf,
    pub revision: String,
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
        fingerprint: revision(harness_directory)?,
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
/// checked, and each whose adapter has changed since a check found it matching. `published` says
/// which adapter the daemon loaded for each harness that keeps a copy, and is asked only once a
/// check is found. A harness it does not name says nothing: its copy is not checked any more, or
/// the daemon could not say. When the directory it names is another than the one checked, as when
/// a person's own directory comes to shadow the shipped one, the check no longer says anything
/// about it.
pub(crate) fn stale(
    home: &Path,
    published: impl FnOnce() -> BTreeMap<String, Published>,
) -> Vec<Stale> {
    let Ok(entries) = std::fs::read_dir(directory(home)) else { return Vec::new() };
    let mut checks: Vec<Record> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| !name.starts_with('.'))
                && entry.path().extension().is_some_and(|extension| extension == "json")
        })
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .filter(|checked: &Record| checked.copy != Copy::None)
        .collect();
    if checks.is_empty() {
        return Vec::new();
    }
    checks.sort_by(|a, b| a.harness.cmp(&b.harness));
    let published = published();
    checks
        .into_iter()
        .filter_map(|checked| {
            let loaded =
                published.get(&checked.harness).filter(|loaded| !loaded.revision.is_empty())?;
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
                _ if !same_directory(&loaded.directory, &checked.directory) => unchecked(),
                Copy::Differs => (
                    "differs",
                    format!(
                        "{}'s copy of Muster's adapter differs from this Muster's: {refresh}",
                        checked.name
                    ),
                ),
                Copy::Matches if loaded.revision != checked.fingerprint => unchecked(),
                Copy::Matches | Copy::None => return None,
            };
            Some(Stale { harness: checked.harness, warning, state })
        })
        .collect()
}

/// Whether two paths name one directory. A check records the path it was given, which on a
/// machine reached over SSH is the link `~/.muster/extras` and not the versioned directory the
/// daemon loads through it.
fn same_directory(a: &Path, b: &Path) -> bool {
    a == b || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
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

    /// The daemon's answer for `harness`: it loaded the adapter in `directory` at `revision`.
    fn loaded(directory: &Path, revision: &str) -> BTreeMap<String, Published> {
        let published =
            Published { directory: directory.to_path_buf(), revision: revision.to_string() };
        BTreeMap::from([("sprocket".to_string(), published)])
    }

    fn check(scratch: &Scratch, copy: Copy) {
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &scratch.harness(),
            copy,
            false,
            By::Person,
        )
        .unwrap();
    }

    fn recorded(scratch: &Scratch) -> String {
        read(&scratch.home(), "sprocket").unwrap().fingerprint
    }

    #[test]
    fn a_copy_that_differed_when_checked_is_said_to_differ() {
        let scratch = Scratch::new("differs");
        check(&scratch, Copy::Differs);
        let stale = stale(&scratch.home(), || loaded(&scratch.harness(), &recorded(&scratch)));
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].state, "differs");
        assert_eq!(
            stale[0].warning,
            "Sprocket's copy of Muster's adapter differs from this Muster's: muster harness \
             refresh sprocket"
        );
    }

    /// The revision the daemon published is the whole answer: a window reads no file of the
    /// directory, so an edit the daemon has not loaded yet says nothing.
    #[test]
    fn a_matching_copy_is_judged_by_the_revision_the_daemon_published() {
        let scratch = Scratch::new("published");
        check(&scratch, Copy::Matches);
        let revision = recorded(&scratch);
        std::fs::write(scratch.harness().join("plugin/hooks.json"), "{\"new\": 1}").unwrap();
        assert!(stale(&scratch.home(), || loaded(&scratch.harness(), &revision)).is_empty());

        let stale = stale(&scratch.home(), || loaded(&scratch.harness(), "another"));
        assert_eq!(stale[0].state, "unchecked", "{stale:?}");
        assert!(stale[0].warning.contains("changed since its copy was checked"));
    }

    #[test]
    fn no_copy_or_no_published_revision_says_nothing() {
        let scratch = Scratch::new("none");
        check(&scratch, Copy::None);
        let nobody_asked = || -> BTreeMap<String, Published> { panic!("the daemon was asked") };
        assert!(stale(&scratch.home(), nobody_asked).is_empty());

        check(&scratch, Copy::Matches);
        assert!(stale(&scratch.home(), BTreeMap::new).is_empty(), "the daemon lists no copy");
        let unread = || loaded(&scratch.harness(), "");
        assert!(stale(&scratch.home(), unread).is_empty(), "the daemon could not read it");
    }

    #[test]
    fn a_check_of_another_directory_than_the_one_in_use_is_unchecked() {
        let scratch = Scratch::new("moved");
        check(&scratch, Copy::Matches);
        let elsewhere = scratch.0.join("own/sprocket");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let stale = stale(&scratch.home(), || loaded(&elsewhere, &recorded(&scratch)));
        assert_eq!(stale[0].state, "unchecked", "{stale:?}");
    }

    /// A check made through a link to the directory, as one on a machine reached over SSH is,
    /// is a check of the directory the daemon loads through it.
    #[test]
    fn a_check_through_a_link_is_a_check_of_the_directory_it_leads_to() {
        let scratch = Scratch::new("linked");
        let link = scratch.0.join("extras");
        std::os::unix::fs::symlink(&scratch.0, &link).unwrap();
        record(
            &scratch.home(),
            "sprocket",
            "Sprocket",
            &link.join("sprocket"),
            Copy::Matches,
            false,
            By::Person,
        )
        .unwrap();
        let resolved = scratch.harness().canonicalize().unwrap();
        assert!(stale(&scratch.home(), || loaded(&resolved, &recorded(&scratch))).is_empty());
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
