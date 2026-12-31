//! Stand-in shell scripts that share one checked-in executable inode.
//!
//! On macOS, `syspolicyd` scans every newly created executable inode on its first `execve`,
//! stalling tests that generate fresh `#!/bin/sh` files under load. Pointing each stand-in at
//! one checked-in dispatcher and storing the per-test body in a non-executable sibling file
//! avoids creating new executable inodes at test time.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::scratch::scratch_home;

const DISPATCHER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fake-agent/run-body.sh");

/// Where [`write_script`] and [`write_local_script`] store the non-executable body for `path`.
pub fn script_body_path(path: &Path) -> PathBuf {
    let parent = path.parent().expect("a stand-in script sits in a directory");
    let name = path.file_name().expect("a stand-in script has a file name");
    parent.join(".bodies").join(name)
}

/// Installs a stand-in script at `path` whose body runs through the checked-in dispatcher via a
/// symlink. Use this for stand-ins on `PATH` (`bin/codex`, `bin/agy`, `bin/fake-login-shell`).
pub fn write_script(path: &Path, body: &str) {
    write_body(path, body);
    let _ = std::fs::remove_file(path);
    std::os::unix::fs::symlink(DISPATCHER, path)
        .expect("the test directory accepts a symlink to the stand-in dispatcher");
}

/// Installs a stand-in script at `path` whose canonical path stays inside `path`'s directory,
/// using a hard link to the checked-in dispatcher (falling back to a copy across filesystems).
/// Use this for harness helpers whose paths are canonicalized against their harness directory.
pub fn write_local_script(path: &Path, body: &str) {
    write_body(path, body);
    link_or_copy_executable(Path::new(DISPATCHER), path);
}

/// Has the copies that a daemon on this machine makes wait just before their end, until this is
/// dropped. The daemon has to be started with [`HeldCopies::path`] as its `PATH`.
#[derive(Debug)]
pub struct HeldCopies {
    directory: PathBuf,
}

impl HeldCopies {
    /// `name` is as [`scratch_home`] takes it.
    pub fn begin(name: &str) -> HeldCopies {
        let directory = scratch_home(name);
        let held = directory.join("held");
        std::fs::write(&held, "").expect("the test directory is writable");
        let body = format!(
            "while [ -e '{}' ]; do sleep 0.02; done\nexec /bin/cat \"$@\"\n",
            held.display()
        );
        // What unpacks a copy runs it once it has read everything.
        write_script(&directory.join("cat"), &body);
        HeldCopies { directory }
    }

    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.directory.display())
    }
}

impl Drop for HeldCopies {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.directory.join("held"));
    }
}

/// Places a read-only checked-in executable at `to` without creating a new executable inode when
/// `from` and `to` share a filesystem, falling back to a copy across filesystems.
///
/// Never use this for a path a test writes to or truncates, because a hard link shares the
/// repository file's inode.
pub fn link_or_copy_executable(from: &Path, to: &Path) {
    let _ = std::fs::remove_file(to);
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).expect("the executable can be copied into the test directory");
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))
            .expect("the copied executable can be made runnable");
    }
}

fn write_body(path: &Path, body: &str) {
    let body_path = script_body_path(path);
    if let Some(parent) = body_path.parent() {
        std::fs::create_dir_all(parent).expect("the stand-in bodies directory is writable");
    }
    std::fs::write(&body_path, body).expect("the stand-in body is writable");
}
