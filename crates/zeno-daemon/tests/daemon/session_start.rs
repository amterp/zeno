//! `zeno-daemon session-start`, and the Claude Code and Codex hooks that hand what it prints to
//! the agent: run as the harness runs them, with the environment a Zeno pane has or lacks.
//! Antigravity's, which needs the pane's terminal, is in `agy.rs`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const DAEMON: &str = env!("CARGO_BIN_EXE_zeno-daemon");
const EXTRAS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras");

/// A pane's environment and nothing of the pane running this test, which may be a Zeno pane.
fn in_pane(command: &mut Command, pane: Option<(&str, &str)>, scratch: &Path) {
    command.env_clear().env("PATH", std::env::var("PATH").unwrap_or_default());
    command.env("HOME", scratch).env("TMPDIR", scratch).env("ZENO_DAEMON", DAEMON);
    if let Some((id, callsign)) = pane {
        command.env("ZENO_PANE", id).env("ZENO_CALLSIGN", callsign);
        command.env("ZENO_DAEMON_SOCKET", scratch.join("no-daemon.sock"));
    }
}

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("zeno-session-start-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn run(mut command: Command, stdin: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_daemon_tells_a_pane_its_callsign_and_nothing_outside_one() {
    let scratch = scratch("daemon");
    let mut command = Command::new(DAEMON);
    command.arg("session-start");
    in_pane(&mut command, Some(("p1w3r0ab2n", "otter")), &scratch);
    let inside = run(command, "");
    assert!(inside.status.success());
    let text = stdout(&inside);
    assert!(text.starts_with("# Zeno\n"), "{text}");
    assert!(text.contains("callsign `otter`, id `p1w3r0ab2n`"), "{text}");
    for verb in ["zeno canvas open", "zeno msg post", "zeno pane new --helper", "zeno watch add"] {
        assert!(text.contains(verb), "the text leaves out `{verb}`: {text}");
    }

    let mut command = Command::new(DAEMON);
    command.arg("session-start");
    in_pane(&mut command, None, &scratch);
    let outside = run(command, "");
    assert!(outside.status.success());
    assert_eq!(stdout(&outside), "");

    let mut command = Command::new(DAEMON);
    command.arg("session-start");
    in_pane(&mut command, Some(("p1w3r0ab2n", "otter")), &scratch);
    command.env("ZENO_SESSION_START", "off");
    let opted_out = run(command, "");
    assert!(opted_out.status.success());
    assert_eq!(stdout(&opted_out), "");

    let mut command = Command::new(DAEMON);
    command.args(["session-start", "--bogus"]);
    in_pane(&mut command, Some(("p1w3r0ab2n", "otter")), &scratch);
    let refused = run(command, "");
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(stdout(&refused), "");
}

/// The SessionStart group of a plugin's `hooks.json` that runs `session-start`.
fn session_start_group(harness: &str) -> Value {
    let path = format!("{EXTRAS}/harnesses/{harness}/plugin/hooks/hooks.json");
    let hooks: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let groups = hooks["hooks"]["SessionStart"].as_array().unwrap();
    let mut ours = groups.iter().filter(|group| {
        group["hooks"].as_array().unwrap().iter().any(|hook| {
            hook["command"].as_str().is_some_and(|command| command.contains("\" session-start"))
        })
    });
    let group = ours.next().unwrap_or_else(|| panic!("{path} runs no session-start"));
    assert!(ours.next().is_none(), "{path} runs session-start twice");
    group.clone()
}

/// Claude Code and Codex both add a SessionStart hook's plain stdout to the model's context.
#[test]
fn claude_code_and_codex_hooks_print_it_in_a_pane_and_nothing_elsewhere() {
    for harness in ["claude", "codex"] {
        let scratch = scratch(harness);
        let group = session_start_group(harness);
        // A resumed session already holds what its start was told.
        assert_eq!(group["matcher"], "startup|clear|compact", "{harness}");
        let hook = group["hooks"][0]["command"].as_str().unwrap();
        let input = json!({"hook_event_name": "SessionStart", "source": "startup"}).to_string();

        let mut command = Command::new("sh");
        command.args(["-c", hook]);
        in_pane(&mut command, Some(("p2abc", "heron")), &scratch);
        let inside = run(command, &input);
        assert!(inside.status.success(), "{harness}");
        assert!(stdout(&inside).contains("callsign `heron`, id `p2abc`"), "{harness}");

        let mut command = Command::new("sh");
        command.args(["-c", hook]);
        in_pane(&mut command, None, &scratch);
        let outside = run(command, &input);
        assert!(outside.status.success(), "{harness}");
        assert_eq!(stdout(&outside), "", "{harness}");

        let mut command = Command::new("sh");
        command.args(["-c", hook]);
        in_pane(&mut command, Some(("p2abc", "heron")), &scratch);
        command.env("ZENO_SESSION_START", "0");
        let opted_out = run(command, &input);
        assert!(opted_out.status.success(), "{harness}");
        assert_eq!(stdout(&opted_out), "", "{harness}");

        // A daemon too old to know the subcommand refuses it on stderr, which must not fail the
        // session's start or reach the model.
        let old = scratch.join("old-daemon");
        std::fs::write(&old, "#!/bin/sh\necho 'session-start is not an option' >&2\nexit 1\n")
            .unwrap();
        std::fs::set_permissions(&old, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", hook]);
        in_pane(&mut command, Some(("p2abc", "heron")), &scratch);
        command.env("ZENO_DAEMON", &old);
        let older = run(command, &input);
        assert!(older.status.success(), "{harness}");
        assert_eq!(stdout(&older), "", "{harness}");
        assert_eq!(String::from_utf8_lossy(&older.stderr), "", "{harness}");
    }
}
