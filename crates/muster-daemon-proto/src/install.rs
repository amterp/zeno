//! Where an install's daemon listens.
//!
//! One daemon runs per machine per install (MIP-3, section 1; Fencil:
//! daemon-protocol-and-versioning). An install is a build that ships
//! as one unit: a release, or one checkout's development build. Each gets its own socket, so a
//! development build never adopts the release daemon, two working trees never adopt each other's,
//! and a release adopts the release daemon already running after an upgrade - which is what keeps
//! an upgrade from ending every agent.
//!
//! The name is fixed when this crate is built (`build.rs`), so the daemon and every client built
//! beside it agree on it without being told. `MUSTER_INSTALL` names it for a build that ships;
//! otherwise it is `dev-` and a hash of the checkout's path. Tests never use it: they start a
//! daemon on a socket of their own.

use std::path::{Path, PathBuf};

/// This build's install.
pub const INSTALL: &str = env!("MUSTER_DAEMON_INSTALL");

pub const SSH_COORDINATOR_FILE: &str = "ssh-coordinator";

pub fn ssh_coordinator_record(muster_home: &Path) -> PathBuf {
    muster_home.join("state").join(INSTALL).join(SSH_COORDINATOR_FILE)
}

/// Whether [`INSTALL`] is this checkout's own rather than one `MUSTER_INSTALL` named, so a build
/// that would start a daemon beside an installed Muster's can say so without knowing how
/// `build.rs` spells a checkout's name.
pub const IS_CHECKOUT: bool = !env!("MUSTER_DAEMON_INSTALL_IS_CHECKOUT").is_empty();

/// What a daemon says on its stderr when it finds another serving its socket, and exits.
///
/// A start that can see the daemon's exit status reads the same thing from that. One through
/// Launch Services cannot, so it reads this line instead, and the daemon and its launcher share
/// the words rather than each spelling them.
pub const ANOTHER_SERVES: &str = "another daemon is already serving";

/// The socket this build's daemon listens on, under a Muster home.
pub fn socket_path(muster_home: &Path) -> PathBuf {
    muster_home.join("daemon").join(format!("{INSTALL}.sock"))
}

/// Where files dropped on a daemon's panes from another machine are copied, beside its socket:
/// `daemon.drops` for `daemon.sock`, as the image cache is `daemon.images`. The window writes
/// there over SSH and the daemon deletes what has aged, so both take the path from here.
pub fn drops_directory(socket: &Path) -> PathBuf {
    socket.with_extension("drops")
}

/// Where a daemon and the `muster` commands run on its machine record how Muster is used:
/// `daemon.telemetry` for `daemon.sock`. Both take the path from here.
pub fn telemetry_directory(socket: &Path) -> PathBuf {
    socket.with_extension("telemetry")
}

/// Where the app of the install whose daemon serves `socket` records how Muster is used, and keeps
/// what it gathered from other machines. The shell names the same directory (`telemetryPath`).
/// None for a socket that is not an install's own, such as a test's.
pub fn app_telemetry_directory(socket: &Path) -> Option<PathBuf> {
    let install = socket.file_stem()?;
    let directory = socket.parent()?;
    let home = directory.parent()?;
    (directory.file_name()? == "daemon" && socket.extension()? == "sock")
        .then(|| home.join("state").join(install).join("telemetry"))
}

/// Where a machine keeps the harness directories another machine's app syncs to it, under a
/// Muster home. Apart from `harnesses/`, which is the machine's own and is never written to by a
/// sync.
pub fn synced_harnesses(muster_home: &Path) -> PathBuf {
    muster_home.join("synced").join("harnesses")
}

/// Where a machine keeps the harness directories of the packages installed on the machine an
/// app runs on, synced to it under a Muster home: `<name>/harnesses/` for each package. Apart
/// from `packages/`, which holds what was installed on the machine itself.
pub fn synced_packages(muster_home: &Path) -> PathBuf {
    muster_home.join("synced").join("packages")
}

/// Where Muster keeps everything of its own on this machine: `MUSTER_HOME`, else `~/.muster`.
///
/// The rule `docs/configuration.md` states and the shell applies (`MusterHome.swift`), asked of
/// whatever environment the caller has. `None` when neither variable says anything.
pub fn muster_home(lookup: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
    if let Some(explicit) = set("MUSTER_HOME") {
        return Some(PathBuf::from(explicit));
    }
    Some(Path::new(&set("HOME")?).join(".muster"))
}

/// The name of the directory beside a daemon that holds its data: Ghostty's terminfo and shell
/// integration, and the built-in Lua plugins.
pub const DAEMON_DATA: &str = "muster-daemon-data";

/// Where the directory is for a daemon at `executable` when `--data` does not say: in the
/// bundle's `Contents/Resources` for one in a bundle's `Contents/MacOS`, where `./dev --bundle`
/// puts it, and beside the executable anywhere else.
pub fn daemon_data_beside(executable: &Path) -> PathBuf {
    let folder = executable.parent();
    let contents = folder.and_then(Path::parent);
    let named = |path: Option<&Path>, name: &str| {
        path.and_then(Path::file_name).is_some_and(|file| file == name)
    };
    match contents {
        Some(contents) if named(folder, "MacOS") && named(Some(contents), "Contents") => {
            contents.join("Resources").join(DAEMON_DATA)
        }
        _ => executable.with_file_name(DAEMON_DATA),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_is_a_name_a_file_can_have() {
        assert!(!INSTALL.is_empty());
        assert!(INSTALL.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }

    /// `build.rs` says both, and they have to agree: an unnamed install is the checkout's, and
    /// only it is named `dev-` and a hash.
    #[test]
    fn a_checkout_install_is_the_one_build_rs_names_for_the_checkout() {
        assert_eq!(IS_CHECKOUT, INSTALL.starts_with("dev-"), "install {INSTALL}");
    }

    #[test]
    fn the_socket_is_named_for_the_install_under_the_home() {
        let path = socket_path(Path::new("/home/someone/.muster"));
        assert_eq!(path, Path::new("/home/someone/.muster/daemon").join(format!("{INSTALL}.sock")));
    }

    #[test]
    fn the_apps_usage_records_are_found_from_its_daemons_socket() {
        let home = Path::new("/home/someone/.muster");
        assert_eq!(
            app_telemetry_directory(&socket_path(home)),
            Some(home.join("state").join(INSTALL).join("telemetry"))
        );
        assert_eq!(app_telemetry_directory(Path::new("/tmp/test-1/daemon.sock")), None);
    }

    #[test]
    fn muster_home_wins_over_home_and_an_empty_one_does_not_count() {
        let environment = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_string())
            }
        };
        assert_eq!(
            muster_home(environment(&[("MUSTER_HOME", "/elsewhere"), ("HOME", "/home/a")])),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            muster_home(environment(&[("MUSTER_HOME", ""), ("HOME", "/home/a")])),
            Some(PathBuf::from("/home/a/.muster"))
        );
        assert_eq!(muster_home(environment(&[])), None);
    }
}
