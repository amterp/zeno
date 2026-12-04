use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};

use crate::persistence::until_saved;
use crate::reopen::{close, reopened};
use crate::support::*;

struct Reporter {
    input: PathBuf,
    directory: PathBuf,
    token: String,
    pid: i32,
}

impl Reporter {
    fn start(daemon: &Daemon, control: &mut Control, pane: &str, tab: &str) -> Self {
        let directory = daemon.root().join(format!("{pane}-work"));
        fs::create_dir_all(&directory).unwrap();
        let command = "stty -echo; printf '%s\\n' \"$$\" \"$OSC7577_TOKEN\" > identity; \
            echo ready; while read -r next; do cat report; echo emitted >> emitted; done";
        make(
            control,
            proto::pane_request::Create {
                cwd: Some(directory.to_string_lossy().into_owned()),
                command: Some(command.to_string()),
                ..create(pane, in_new_tab(tab))
            },
        );
        until_text(control, pane, "ready");
        let text = written(&directory.join("identity"));
        let mut lines = text.lines();
        let pid = lines.next().unwrap().parse().unwrap();
        let token = lines.next().unwrap().to_string();
        assert_eq!(token.len(), 64);
        assert_ne!(token, "inherited-token");
        Self { input: directory.join("report"), directory, token, pid }
    }

    fn frame(&self, pid: i32, token: &str, argv: &[&str]) -> String {
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let encoded = argv.iter().map(|arg| STANDARD.encode(arg)).collect::<Vec<_>>().join(",");
        let cwd = STANDARD.encode(self.directory.to_str().unwrap());
        let body = format!("pid={pid}:time={seconds}:argv={encoded}:cwd={cwd}");
        let hash = Sha256::digest(format!("{body}:{token}"));
        format!("\x1b]7577;{body}:mac={hash:x}\x1b\\")
    }

    fn emit(&self, daemon: &Daemon, pane: &str, bytes: &[u8]) {
        fs::write(&self.input, bytes).unwrap();
        daemon.type_into(pane, "report");
    }
}

fn config(daemon: &Daemon, source: &str) {
    let directory = daemon.root().join("home/.muster");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("config.toml"), source).unwrap();
}

fn trusted(daemon: &Daemon, directory: &Path) -> PathBuf {
    let program = directory.join("resume-probe");
    fs::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$@\" > resumed-arguments\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let path = program.to_str().unwrap();
    let cwd = directory.to_str().unwrap();
    config(
        daemon,
        &format!(
            r#"
        [[resume.rules]]
        command = {path:?}
        directory = {cwd:?}
        [resume.rules.flags]
        "--session" = {{ action = "keep", value = true }}
        "--noise" = {{ action = "drop", value = true }}
    "#
        ),
    );
    program
}

fn state(daemon: &Daemon) -> String {
    fs::read_to_string(daemon.root().join("daemon.state.json")).unwrap_or_default()
}

fn running_without_privileges() -> bool {
    // SAFETY: geteuid only reads the current process's uid.
    unsafe { libc::geteuid() != 0 }
}

#[test]
fn signed_program_resume_restores_literal_arguments_and_drops_other_flags() {
    if !running_without_privileges() {
        return;
    }
    let mut daemon = daemon_with(&[("OSC7577_TOKEN", "inherited-token")]);
    let mut control = daemon.connect();
    let reporter = Reporter::start(&daemon, &mut control, "p1", "t1");
    let program = trusted(&daemon, &reporter.directory);
    let literal = "$(touch should-not-exist); a b";
    let arguments = [program.to_str().unwrap(), "--session", literal, "--noise", "discarded"];
    let frame = reporter.frame(reporter.pid, &reporter.token, &arguments);
    reporter.emit(&daemon, "p1", frame.as_bytes());
    until_saved(&daemon, "program_resume");
    assert!(!state(&daemon).contains(&reporter.token));

    let mut control = crate::resume::restarted(&mut daemon, &mut control);

    assert_eq!(
        written(&reporter.directory.join("resumed-arguments")),
        format!("--session\n{literal}\n")
    );
    let pane = crate::persistence::record(&snapshot(&mut control), "p1").clone();
    assert!(pane.resume.is_none());
    assert!(pane.command.is_none());
    assert!(!reporter.directory.join("should-not-exist").exists());
}

#[test]
fn handoff_carries_a_partial_report_and_reopen_rechecks_the_current_rules() {
    if !running_without_privileges() {
        return;
    }
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let reporter = Reporter::start(&daemon, &mut control, "p1", "t1");
    let program = trusted(&daemon, &reporter.directory);
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "example"],
    );
    let (beginning, ending) = frame.as_bytes().split_at(frame.len() / 2);
    reporter.emit(&daemon, "p1", beginning);
    written(&reporter.directory.join("emitted"));
    let replacing = daemon.start_replacing(None);
    assert_eq!(daemon.finish_replacing(replacing).outcome(), proto::Outcome::Done);
    let mut control = daemon.connect();
    reporter.emit(&daemon, "p1", ending);
    until_saved(&daemon, "program_resume");

    close(&mut control, "p1");
    config(&daemon, "[resume]\nrules = []\n");
    reopened(&mut control, "p1", "t2");
    let shell = reporter.directory.join("shell-ready");
    daemon.type_into("p1", &format!("echo ready > '{}'", shell.display()));
    until_file(&shell, "the plain shell after reopening");
    assert!(!reporter.directory.join("resumed-arguments").exists());
}
