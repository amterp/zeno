//! Files dropped on a pane from the Finder of another machine, which the window that drew the
//! pane copies over SSH into `<drop-id>/<name>` under `install::drops_directory` (muster-seam's
//! `file_drop`).
//! Nothing here writes them. This removes each one a week after it came, as the image cache
//! does with pasted images.
//!
//! Each drop has a private directory owned by the daemon's user. The sweep checks its contents
//! before removing it. A symlink is removed as a link, never followed.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use muster_core::diagnostics::log;
use muster_core::fields;

use crate::clock;

const RETENTION: Duration = Duration::from_hours(168);
const SWEEP_EVERY: Duration = Duration::from_hours(1);

pub(crate) struct Drops {
    path: PathBuf,
}

impl Drops {
    pub(crate) fn beside(socket: &Path) -> Drops {
        Drops { path: muster_daemon_proto::install::drops_directory(socket) }
    }

    /// Removes old drops now and every hour after, on a thread of its own.
    pub(crate) fn start_sweeping(self) {
        let spawned = std::thread::Builder::new().name("drops".to_string()).spawn(move || {
            loop {
                if let Err(error) = self.sweep_at(clock::machine_wall()) {
                    sweep_failed(&self.path, &error);
                }
                std::thread::sleep(SWEEP_EVERY);
            }
        });
        if let Err(error) = spawned {
            log::warn(
                "daemon.drops.sweep_failed",
                fields! {
                    "why" => format!("could not start the drops thread: {error}"),
                    "impact" => "files dropped on panes from another machine are never removed",
                    "check" => "the process's thread limit",
                },
            );
        }
    }

    fn sweep_at(&self, now: SystemTime) -> io::Result<()> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !private_directory(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the drops directory must be a private directory owned by this user",
            ));
        }
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(is_drop_name)
                && let Err(error) = sweep_drop(&entry.path(), now)
            {
                sweep_failed(&entry.path(), &error);
            }
        }
        Ok(())
    }
}

fn sweep_failed(path: &Path, error: &io::Error) {
    log::warn(
        "daemon.drops.sweep_failed",
        fields! {
            "path" => path.display().to_string(),
            "why" => error.to_string(),
            "impact" => "files dropped on panes from another machine are kept past a week",
            "check" => "that the directory is a private one this user owns",
        },
    );
}

fn sweep_drop(drop: &Path, now: SystemTime) -> io::Result<()> {
    let metadata = fs::symlink_metadata(drop)?;
    if !private_directory(&metadata)
        || now.duration_since(metadata.modified()?).unwrap_or_default() <= RETENTION
    {
        return Ok(());
    }
    let uid = metadata.uid();
    let mut directories = vec![drop.to_owned()];
    let mut read_only = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.uid() != uid {
                return Ok(());
            }
            if metadata.is_dir() {
                if metadata.permissions().mode() & 0o700 != 0o700 {
                    read_only.push((entry.path(), metadata));
                }
                directories.push(entry.path());
            } else if !(metadata.is_file() || metadata.is_symlink()) {
                return Ok(());
            }
        }
    }
    // An interrupted upload can leave a directory with SFTP's copied mode.
    for (directory, checked) in read_only {
        let handle = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(directory)?;
        let actual = handle.metadata()?;
        if (actual.dev(), actual.ino(), actual.uid()) != (checked.dev(), checked.ino(), uid) {
            return Err(io::Error::other("a drop directory changed during the sweep"));
        }
        let mut permissions = actual.permissions();
        permissions.set_mode(permissions.mode() | 0o700);
        handle.set_permissions(permissions)?;
    }
    fs::remove_dir_all(drop)
}

fn private_directory(metadata: &fs::Metadata) -> bool {
    let open_to_others = metadata.permissions().mode() & 0o077 != 0;
    metadata.is_dir() && metadata.uid() == owner() && !open_to_others
}

fn owner() -> u32 {
    // SAFETY: geteuid has no arguments or preconditions.
    unsafe { libc::geteuid() }
}

/// `drop-` and a drawn id, as `file_drop` names a drop's directory.
fn is_drop_name(name: &str) -> bool {
    name.strip_prefix("drop-").is_some_and(|id| {
        (1..=32).contains(&id.len())
            && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{DirBuilder, FileTimes};
    use std::os::unix::fs::{DirBuilderExt, symlink};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path = std::env::temp_dir().join(format!(
                "muster-drops-{name}-{}-{:?}",
                std::process::id(),
                SystemTime::now()
            ));
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn private(path: &Path) {
        DirBuilder::new().mode(0o700).recursive(true).create(path).unwrap();
    }

    fn aged(path: &Path, when: SystemTime) {
        fs::File::open(path).unwrap().set_times(FileTimes::new().set_modified(when)).unwrap();
    }

    #[test]
    fn only_old_drops_a_window_made_are_removed() {
        let scratch = Scratch::new("sweep");
        let drops = Drops::beside(&scratch.0.join("daemon.sock"));
        assert_eq!(drops.path, scratch.0.join("daemon.drops"));
        let now = SystemTime::now();
        let past = now - RETENTION - Duration::from_mins(1);

        let old = drops.path.join("drop-p2t6nrkwf0");
        private(&old);
        fs::write(old.join("report.pdf"), b"pdf").unwrap();
        let outside = scratch.0.join("precious.txt");
        fs::write(&outside, b"keep").unwrap();
        symlink(&outside, old.join("link.txt")).unwrap();
        aged(&old, past);

        let young = drops.path.join("drop-young1");
        private(&young);
        fs::write(young.join("a.png"), b"png").unwrap();

        let foreign = drops.path.join("notes");
        private(&foreign);
        aged(&foreign, past);

        let nested = drops.path.join("drop-nested1");
        private(&nested.join("inner"));
        fs::write(nested.join("inner/notes"), b"contents").unwrap();
        symlink(&scratch.0, nested.join("inner/outside")).unwrap();
        fs::set_permissions(nested.join("inner"), fs::Permissions::from_mode(0o555)).unwrap();
        aged(&nested, past);

        let special = drops.path.join("drop-special1");
        private(&special.join("inner"));
        fs::write(special.join("notes"), b"keep the whole drop").unwrap();
        let pipe = special.join("inner/pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        aged(&special, past);

        let linked = drops.path.join("drop-linked1");
        symlink(&scratch.0, &linked).unwrap();

        drops.sweep_at(now).unwrap();
        assert!(!old.exists());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
        assert!(young.join("a.png").exists());
        assert!(foreign.exists());
        assert!(!nested.exists());
        assert!(special.join("notes").is_file());
        assert!(pipe.exists());
        assert!(fs::symlink_metadata(&linked).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_missing_directory_is_nothing_to_sweep_and_an_open_one_is_left_alone() {
        let scratch = Scratch::new("open");
        let drops = Drops { path: scratch.0.join("daemon.drops") };
        drops.sweep_at(SystemTime::now()).unwrap();

        DirBuilder::new().mode(0o755).recursive(true).create(&drops.path).unwrap();
        fs::set_permissions(&drops.path, fs::Permissions::from_mode(0o755)).unwrap();
        let old = drops.path.join("drop-abc");
        private(&old);
        aged(&old, SystemTime::now() - RETENTION - Duration::from_mins(1));
        assert!(drops.sweep_at(SystemTime::now()).is_err());
        assert!(old.exists());
    }

    #[test]
    fn drop_names_are_the_ones_file_drop_draws() {
        assert!(is_drop_name("drop-p2t6nrkwf0"));
        assert!(!is_drop_name("drop-"));
        assert!(!is_drop_name("drop-../x"));
        assert!(!is_drop_name("drop-ABC"));
        assert!(!is_drop_name("image-0"));
    }
}
