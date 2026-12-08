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

/// Records a script's arguments. The shell writes them one at a time, so the file takes its name
/// only once it is whole.
const RECORD_ARGUMENTS: &str = "printf '%s\\n' \"$@\" > arguments.part\n\
     mv arguments.part resumed-arguments\n";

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
                directory: Some(directory.to_string_lossy().into_owned()),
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

fn resume_rules(daemon: &Daemon, source: &str) {
    let directory = daemon.root().join("home/.muster");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("resume.toml"), source).unwrap();
}

fn trusted(daemon: &Daemon, directory: &Path, command: &str) {
    let program = directory.join("resume-probe");
    // Hard-linked copy rather than a symlink: authorize canonicalizes the executable path, and a
    // symlink to fake-agent/run-body.sh would look for .bodies/ beside fake-agent instead of here.
    muster_harness::write_local_script(&program, RECORD_ARGUMENTS);
    let path = program.to_str().unwrap();
    let cwd = directory.to_str().unwrap();
    resume_rules(
        daemon,
        &format!(
            r#"
        [[rules]]
        command = {command:?}
        executable = {path:?}
        directory = {cwd:?}
        [rules.flags]
        "--session" = {{ action = "keep", value = true }}
        "--noise" = {{ action = "drop", value = true }}
    "#
        ),
    );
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
    let mut daemon = daemon_with(&[
        ("OSC7577_TOKEN", "inherited-token"),
        ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
    ]);
    let mut control = daemon.connect();
    let reporter = Reporter::start(&daemon, &mut control, "p1", "t1");
    trusted(&daemon, &reporter.directory, "resume-probe");
    let shell = reporter.directory.join("profile-shell");
    // Keep as a direct #!/bin/sh file: SetShell invokes it as a login shell whose argv[0] has no
    // directory path for run-body.sh to resolve.
    fs::write(
        &shell,
        format!(
            "#!/bin/sh\nif [ \"$1\" = -l ]; then shift; fi\nexport PATH='{}':\"$PATH\"\nexec /bin/sh \"$@\"\n",
            reporter.directory.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(proto::SetShell {
            shell: Some(proto::Shell {
                command: Some(shell.display().to_string()),
                ..Default::default()
            }),
        })),
        proto::Outcome::Done,
    );
    let literal = "$(touch should-not-exist); a b";
    let arguments = ["resume-probe", "--session", literal, "--noise", "discarded"];
    let frame = reporter.frame(reporter.pid, &reporter.token, &arguments);
    reporter.emit(&daemon, "p1", frame.as_bytes());
    until_saved(&daemon, "program_resume");
    assert!(!state(&daemon).contains(&reporter.token));

    let another = Reporter::start(&daemon, &mut control, "p2", "t2");
    assert_ne!(reporter.token, another.token);
    let arguments = ["resume-probe", "--session", "should-not-replace"];
    let wrong_token = reporter.frame(reporter.pid, &another.token, &arguments);
    let wrong_pid = reporter.frame(another.pid, &reporter.token, &arguments);
    reporter.emit(&daemon, "p1", format!("{wrong_token}{wrong_pid}\nreports checked\n").as_bytes());
    until_text(&mut control, "p1", "reports checked");
    close(&mut control, "p2");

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
    let program = reporter.directory.join("resume-probe");
    trusted(&daemon, &reporter.directory, program.to_str().unwrap());
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "example"],
    );
    let (beginning, ending) = frame.as_bytes().split_at(frame.len() / 2);
    reporter.emit(&daemon, "p1", &[b"half delivered\n".as_slice(), beginning].concat());
    until_text(&mut control, "p1", "half delivered");
    let replacing = daemon.start_replacing(None);
    assert_eq!(daemon.finish_replacing(replacing).outcome(), proto::Outcome::Done);
    let mut control = daemon.connect();
    reporter.emit(&daemon, "p1", ending);
    until_saved(&daemon, "program_resume");

    close(&mut control, "p1");
    resume_rules(&daemon, "rules = []\n");
    reopened(&mut control, "p1", "t2");
    let shell = reporter.directory.join("shell-ready");
    daemon.type_into("p1", &format!("echo ready > '{}'", shell.display()));
    until_file(&shell, "the plain shell after reopening");
    assert!(!reporter.directory.join("resumed-arguments").exists());
}

#[test]
fn a_trusted_program_comes_back_when_its_pane_is_reopened() {
    if !running_without_privileges() {
        return;
    }
    let daemon = daemon();
    let mut control = daemon.connect();
    let reporter = Reporter::start(&daemon, &mut control, "p1", "t1");
    let program = reporter.directory.join("resume-probe");
    trusted(&daemon, &reporter.directory, program.to_str().unwrap());
    muster_harness::write_local_script(
        &program,
        &format!(
            "trap 'echo interrupted > program-interrupted' INT\n\
         {RECORD_ARGUMENTS}printf '%s\\n' \"$PPID\" >> resumed-parents\n\
         while :; do if IFS= read -r line; then printf '%s\\n' \"$line\" > program-input; fi; done\n"
        ),
    );
    let arguments =
        [program.to_str().unwrap(), "--session", "reopened-session", "--noise", "withheld-value"];
    let frame = reporter.frame(reporter.pid, &reporter.token, &arguments);
    reporter.emit(&daemon, "p1", frame.as_bytes());
    until_saved(&daemon, "program_resume");
    close(&mut control, "p1");
    until_saved(&daemon, "closed_panes");
    let closed: serde_json::Value = serde_json::from_str(&state(&daemon)).unwrap();
    assert!(closed["closed_panes"][0]["pane"]["program_resume"].is_object());
    reopened(&mut control, "p1", "t2");
    let args = reporter.directory.join("resumed-arguments");
    until(
        "the reopened program to record its arguments",
        || fs::read_to_string(&args).is_ok_and(|text| text == "--session\nreopened-session\n"),
        || {
            let log = fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
            let resume_log = log
                .lines()
                .filter(|line| line.contains("program_resume"))
                .collect::<Vec<_>>()
                .join("\n");
            format!("{}\n{resume_log}", screen_text(&mut control, "p1"))
        },
    );
    assert_eq!(written(&args), "--session\nreopened-session\n");
    let parents = reporter.directory.join("resumed-parents");
    let parent = written(&parents);
    let command = process_state(&parent);
    assert!(!command.is_empty());
    assert!(!command.contains("withheld-value"));
    assert!(!command.contains("reopened-session"));
    let mut input = muster_harness::Input::connect(daemon.socket_path());
    input.send(
        "p1",
        proto::input_event::Input::Send(proto::input_event::Send {
            keys: vec!["ctrl+c".to_string()],
            ..Default::default()
        }),
    );
    until_file(
        &reporter.directory.join("program-interrupted"),
        "the resumed program to receive Ctrl-C",
    );
    daemon.type_into("p1", "still-here");
    assert_eq!(written(&reporter.directory.join("program-input")), "still-here\n");

    until(
        "the relaunched process to own the persisted record",
        || {
            serde_json::from_str::<serde_json::Value>(&state(&daemon)).is_ok_and(|disk| {
                disk["panes"][0]["program_resume"].is_object() && disk.get("closed_panes").is_none()
            })
        },
        (),
    );
    close(&mut control, "p1");
    reopened(&mut control, "p1", "t3");
    until(
        "the same program to start again without reporting",
        || written(&parents).lines().count() == 2,
        (),
    );
}

#[test]
fn malformed_resume_toml_warns_and_denies_and_config_toml_is_ignored() {
    if !running_without_privileges() {
        return;
    }
    let daemon = Daemon::start_with_files(&[(
        "resume.toml",
        "[[rules]]\ncommand = \"resume-probe\"\n[rules.flags]\n\"--session\" = { actoin = \"keep\", value = true }\n",
    )]);
    let log_count = |needle: &str| {
        let log = fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
        log.lines().filter(|line| line.contains(needle)).count()
    };
    let wait_log = |what: &str, needle: &str, min: usize| {
        until(
            what,
            || log_count(needle) >= min,
            || fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default(),
        );
    };
    let warn_needle = "\"level\":\"warn\"";
    let invalid_needle = "\"event\":\"daemon.program_resume.invalid_rules\"";
    let denied_needle = "\"event\":\"daemon.program_resume.denied\"";
    until(
        "daemon startup warning for malformed resume.toml",
        || {
            let log = fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
            log.lines().any(|line| line.contains(invalid_needle) && line.contains(warn_needle))
        },
        || fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default(),
    );

    let mut control = daemon.connect();
    let reporter = Reporter::start(&daemon, &mut control, "p1", "t1");
    let program = reporter.directory.join("resume-probe");
    muster_harness::write_local_script(&program, RECORD_ARGUMENTS);

    // Malformed resume.toml warns again and denies registration.
    let warns_before = log_count(invalid_needle);
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "blocked-by-malformed"],
    );
    reporter.emit(&daemon, "p1", frame.as_bytes());
    wait_log("malformed resume.toml denial", denied_needle, 1);
    assert!(log_count(invalid_needle) > warns_before);

    // A dangling resume.toml symlink warns and denies registration rather than acting absent.
    let muster_dir = daemon.root().join("home/.muster");
    let rules_path = muster_dir.join("resume.toml");
    fs::remove_file(&rules_path).unwrap();
    std::os::unix::fs::symlink(muster_dir.join("missing-target.toml"), &rules_path).unwrap();
    let warns_before = log_count(invalid_needle);
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "blocked-by-dangling"],
    );
    reporter.emit(&daemon, "p1", frame.as_bytes());
    wait_log("dangling symlink denial", denied_needle, 2);
    assert!(log_count(invalid_needle) > warns_before);

    // Rules placed only in config.toml are never read (no fallback).
    fs::remove_file(&rules_path).unwrap();
    fs::write(
        muster_dir.join("config.toml"),
        format!(
            "[[resume.rules]]\ncommand = {:?}\nexecutable = {:?}\ndirectory = {:?}\n\
             [resume.rules.flags]\n\"--session\" = {{ action = \"keep\", value = true }}\n",
            program.to_str().unwrap(),
            program.to_str().unwrap(),
            reporter.directory.to_str().unwrap(),
        ),
    )
    .unwrap();
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "config-toml-ignored"],
    );
    reporter.emit(&daemon, "p1", frame.as_bytes());
    wait_log("config.toml non-fallback denial", denied_needle, 3);

    // Fixing resume.toml allows registration and only the allowed session is saved.
    trusted(&daemon, &reporter.directory, program.to_str().unwrap());
    let frame = reporter.frame(
        reporter.pid,
        &reporter.token,
        &[program.to_str().unwrap(), "--session", "allowed-now"],
    );
    reporter.emit(&daemon, "p1", frame.as_bytes());
    until_saved(&daemon, "allowed-now");
    let saved = state(&daemon);
    assert!(!saved.contains("blocked-by-malformed"), "{saved}");
    assert!(!saved.contains("blocked-by-dangling"), "{saved}");
    assert!(!saved.contains("config-toml-ignored"), "{saved}");
}
