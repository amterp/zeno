//! `ssh` from a pane, through Ghostty's shell integration and Zeno's stand-in for the
//! `ghostty +ssh` it calls (`packaging/zeno-daemon-data/bin/ghostty`, `src/ssh.rs`), against
//! an `ssh` of the test's making that records what it was asked. `./dev --ssh` runs the same
//! against a real host.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::daemon_data;

/// Records each run's arguments, answers `-G` as a host `dev@devbox` would, and takes an install
/// as the real one would, failing it when `FAKE_SSH_INSTALL_FAILS` is set.
const FAKE_SSH: &str = r#"#!/bin/sh
printf '%s\n' "$(printf '%s ' "$@" | tr '\n' ' ')" >> "$FAKE_SSH_DIR/runs"
if [ "$1" = "-G" ]; then
    port=22
    while [ "$#" -gt 0 ]; do
        if [ "$1" = -p ]; then shift; port=$1; fi
        shift
    done
    printf 'user dev\nhostname devbox\nport %s\n' "$port"
    exit 0
fi
case "$*" in
    *ControlMaster=yes*)
        cat > "$FAKE_SSH_DIR/installed"
        [ -n "$FAKE_SSH_INSTALL_FAILS" ] && exit 1
        exit 0 ;;
esac
printf '%s\n' "$TERM" > "$FAKE_SSH_DIR/term"
exit 0
"#;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("zeno-ssh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        zeno_harness::write_script(
            &dir.join("bin/ssh"),
            FAKE_SSH.strip_prefix("#!/bin/sh\n").unwrap_or(FAKE_SSH),
        );
        Scratch(dir)
    }

    /// Runs what a pane's `ssh` wrapper runs, and returns every line the fake ssh recorded.
    fn ssh(&self, flags: &[&str], failing: bool) -> Vec<String> {
        self.ssh_with(flags, &["-p", "2222", "devbox"], failing)
    }

    /// [`Scratch::ssh`] with ssh's own arguments given.
    fn ssh_with(&self, flags: &[&str], arguments: &[&str], failing: bool) -> Vec<String> {
        self.ssh_through(env!("CARGO_BIN_EXE_zeno-daemon"), flags, arguments, failing)
    }

    /// [`Scratch::ssh_with`] with the pane's `$ZENO_DAEMON` given.
    fn ssh_through(
        &self,
        daemon: &str,
        flags: &[&str],
        arguments: &[&str],
        failing: bool,
    ) -> Vec<String> {
        let _ = std::fs::remove_file(self.0.join("runs"));
        let path = format!("{}:{}", self.0.join("bin").display(), std::env::var("PATH").unwrap());
        let mut command = Command::new(Path::new(daemon_data()).join("bin/ghostty"));
        command
            .arg("+ssh")
            .args(flags)
            .arg("--")
            .args(arguments)
            .env("PATH", path)
            .env("TERM", "inherited-term")
            .env("ZENO_HOME", self.0.join("home"))
            .env("ZENO_DAEMON", daemon)
            .env("FAKE_SSH_DIR", &self.0);
        if failing {
            command.env("FAKE_SSH_INSTALL_FAILS", "1");
        }
        assert!(command.status().unwrap().success());
        std::fs::read_to_string(self.0.join("runs")).unwrap().lines().map(str::to_string).collect()
    }

    fn term(&self) -> String {
        std::fs::read_to_string(self.0.join("term")).unwrap().trim_end().to_string()
    }

    fn cache(&self) -> PathBuf {
        self.0.join("home/state/ssh-terminfo")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const FORWARDED: &str =
    "-o SendEnv=COLORTERM -o SendEnv=TERM_PROGRAM -o SendEnv=TERM_PROGRAM_VERSION -p 2222 devbox ";

/// The first ssh to a host installs the entry from the daemon's data over a connection of its
/// own, then connects as xterm-ghostty; the host is remembered, and the next ssh just connects.
#[test]
fn the_first_ssh_to_a_host_installs_the_entry_and_the_next_does_not() {
    let scratch = Scratch::new("install");
    let runs = scratch.ssh(&[], false);
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert!(runs[0].starts_with("-G -p 2222 devbox"), "{runs:?}");
    assert!(runs[1].starts_with("-o ControlMaster=yes -o ControlPersist=no -o ControlPath="));
    assert!(runs[1].contains("-p 2222 devbox sh -c '"));
    assert!(runs[1].contains("tic -x -o ~/.terminfo -"));
    assert_eq!(runs[2], FORWARDED);
    assert_eq!(scratch.term(), "xterm-ghostty");
    let source = std::fs::read(Path::new(daemon_data()).join("terminfo/ghostty.terminfo")).unwrap();
    assert_eq!(std::fs::read(scratch.0.join("installed")).unwrap(), source);

    let runs = scratch.ssh(&[], false);
    assert_eq!(runs.len(), 2, "installed once is enough: {runs:?}");
    assert_eq!(runs[1], FORWARDED);
    assert_eq!(scratch.term(), "xterm-ghostty");
}

#[test]
fn the_install_can_use_existing_terminfo_on_a_host_without_tic() {
    let scratch = Scratch::new("without-tic");
    let runs = scratch.ssh(&[], false);
    let (_, install) = runs[1].split_once(" devbox ").unwrap();
    let bin = scratch.0.join("bin");
    std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
    zeno_harness::write_script(
        &bin.join("infocmp"),
        "[ \"$*\" = '-x xterm-ghostty' ] && [ \"$ENTRY_EXISTS\" = yes ]\n",
    );

    for (exists, success) in [("yes", true), ("no", false)] {
        let status = Command::new("/bin/sh")
            .args(["-c", install])
            .env("PATH", &bin)
            .env("ENTRY_EXISTS", exists)
            .status()
            .unwrap();
        assert_eq!(status.success(), success);
    }
}

#[test]
fn the_cache_uses_the_latest_terminfo_version_for_each_port() {
    use sha2::{Digest, Sha256};

    let scratch = Scratch::new("cache-version");
    let cache = scratch.cache();
    let source = std::fs::read(Path::new(daemon_data()).join("terminfo/ghostty.terminfo")).unwrap();
    let hash = format!("{:x}", Sha256::digest(source));
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(
        &cache,
        format!("dev@devbox\ndev@devbox:2222\n{hash} dev@devbox:2223\nold dev@devbox:2223\n"),
    )
    .unwrap();

    for port in ["2222", "2223"] {
        let args = &["devbox", "-p", port];
        let runs = scratch.ssh_with(&[], args, false);
        assert_eq!(runs.len(), 3, "{runs:?}");
        let entries = std::fs::read_to_string(&cache).unwrap();
        assert_eq!(entries.lines().last(), Some(format!("{hash} dev@devbox:{port}").as_str()));
        assert_eq!(scratch.ssh_with(&[], args, false).len(), 2);
    }
    assert_eq!(scratch.ssh(&[], false).len(), 2);
    assert_eq!(scratch.ssh_with(&[], &["devbox", "-p", "2224"], false).len(), 3);
}

/// A host that will not take the entry is reached as xterm-256color, and not remembered.
#[test]
fn a_host_that_will_not_take_the_entry_is_reached_as_xterm_256color() {
    let scratch = Scratch::new("refused");
    let runs = scratch.ssh(&[], true);
    assert_eq!(runs.last().unwrap(), FORWARDED);
    assert_eq!(scratch.term(), "xterm-256color");
    let runs = scratch.ssh(&[], true);
    assert!(runs.iter().any(|run| run.contains("ControlMaster=yes")), "tried again: {runs:?}");
}

#[test]
fn ssh_keeps_the_users_setenv() {
    let scratch = Scratch::new("setenv");
    let runs = scratch.ssh_with(
        &["--terminfo=false"],
        &["-o", "SetEnv=EDITOR=vim VISUAL=nvim", "devbox"],
        false,
    );
    assert_eq!(
        runs,
        ["-o SendEnv=COLORTERM -o SendEnv=TERM_PROGRAM -o SendEnv=TERM_PROGRAM_VERSION \
          -o SetEnv=EDITOR=vim VISUAL=nvim devbox "]
    );
    assert_eq!(scratch.term(), "xterm-256color");
}

/// The wrapper passes `--forward-env=false` without `ssh-env` and `--terminfo=false` without
/// `ssh-terminfo`, as Ghostty's `+ssh` takes them.
#[test]
fn either_feature_off_leaves_its_part_out() {
    let scratch = Scratch::new("features");
    let runs = scratch.ssh(&["--forward-env=false"], false);
    assert_eq!(runs.last().unwrap(), "-p 2222 devbox ");
    assert_eq!(scratch.term(), "xterm-ghostty");
    let runs = scratch.ssh(&["--forward-env=false", "--cache=false"], true);
    assert_eq!(runs.last().unwrap(), "-p 2222 devbox ");
    assert_eq!(scratch.term(), "xterm-256color");
    let runs = scratch.ssh(&["--terminfo=false"], false);
    assert_eq!(runs, [FORWARDED]);
    assert_eq!(scratch.term(), "xterm-256color");
    let runs = scratch.ssh(&["--terminfo=false", "--forward-env=false"], false);
    assert_eq!(runs, ["-p 2222 devbox "]);
    assert_eq!(scratch.term(), "inherited-term");
}

/// ssh that opens no terminal, or asks ssh rather than a host, is run exactly as given: an
/// install would hold a `-N` tunnel open at the install step, and a `-f` or `-G` that exits at
/// once would be taken for a host that has the entry.
#[test]
fn ssh_that_opens_no_terminal_is_run_as_given() {
    let scratch = Scratch::new("as-given");
    let cases: [&[&str]; 12] = [
        &["-N", "-L", "8080:localhost:80", "-p", "2222", "devbox"],
        &["-f", "-N", "-L", "8080:localhost:80", "devbox"],
        &["-fNL", "8080:localhost:80", "devbox"],
        &["-W", "localhost:22", "devbox"],
        &["-O", "check", "devbox"],
        &["-G", "devbox"],
        &["-V"],
        &["-Q", "cipher"],
        &["-s", "devbox", "sftp"],
        &["-p", "2222", "-N", "devbox"],
        &["devbox", "-N", "-L", "8080:localhost:80"],
        &["devbox", "-G"],
    ];
    for arguments in cases {
        let runs = scratch.ssh_with(&[], arguments, false);
        assert_eq!(runs, [format!("{} ", arguments.join(" "))], "{arguments:?}");
        assert!(!scratch.cache().exists(), "{arguments:?} was cached");
    }
}

/// An option's argument is not the destination, and a remote command is not sent with the
/// install: the install connection gets the options and the destination alone.
#[test]
fn the_install_gets_the_destination_without_the_remote_command() {
    let scratch = Scratch::new("command");
    let runs = scratch.ssh_with(
        &[],
        &["-o", "ControlMaster=no", "-p", "2222", "devbox", "ls", "-la"],
        false,
    );
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert!(runs[1].contains("-o ControlMaster=no -p 2222 devbox sh -c "), "{runs:?}");
    assert!(!runs[1].contains("ls -la"), "the command went with the install: {runs:?}");
    assert!(runs[2].ends_with("-o ControlMaster=no -p 2222 devbox ls -la "), "{runs:?}");
}

/// ssh reads options after the destination too, so the install has to be given them: without
/// `-p 2222` it would reach whatever answers on port 22.
#[test]
fn the_install_gets_the_options_after_the_destination() {
    let scratch = Scratch::new("after");
    let runs = scratch.ssh_with(&[], &["devbox", "-p", "2222", "-J", "jump", "ls"], false);
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert!(runs[0].starts_with("-G devbox -p 2222 -J jump"), "{runs:?}");
    assert!(runs[1].contains("devbox -p 2222 -J jump sh -c "), "{runs:?}");
    assert!(runs[2].ends_with("devbox -p 2222 -J jump ls "), "{runs:?}");
}

/// A pane outlives the daemon executable it was told about, which a reinstall or a moved bundle
/// takes away; its ssh then goes on as plain ssh rather than failing.
#[test]
fn a_daemon_that_is_gone_leaves_ssh_working() {
    let scratch = Scratch::new("gone");
    let runs =
        scratch.ssh_through("/nonexistent/zeno-daemon", &[], &["-p", "2222", "devbox"], false);
    assert_eq!(runs, ["-p 2222 devbox "]);
}
