//! What `extras/harnesses/claude/plugin/hooks/hooks.json` tells the daemon, run as Claude Code runs it: each
//! command through a shell, the hook's input on stdin, `$MUSTER_DAEMON` naming a program that
//! writes down what it was asked. A report with `--unless` is written down only when the real
//! `muster-daemon report`, handed the same input, does not leave it out.
//!
//! The inputs are the ones Claude Code 2.1.318 handed its hooks in
//! `corpus/claude-code-2.1.318/background-hooks.jsonl`, so a change to what a sub-agent's hook
//! says about its parent is judged against a recording, not against our idea of the payload.

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const RECORDED_HOOKS: &str =
    include_str!("../../../../corpus/claude-code-2.1.318/background-hooks.jsonl");

fn hooks() -> Value {
    serde_json::from_str(include_str!(
        "../../../../extras/harnesses/claude/plugin/hooks/hooks.json"
    ))
    .unwrap()
}

fn command(event: &str) -> String {
    let hooks = hooks();
    let groups = hooks["hooks"][event].as_array().unwrap_or_else(|| panic!("{event} is hooked"));
    assert_eq!(groups.len(), 1, "{event} has one group");
    groups[0]["hooks"][0]["command"].as_str().unwrap().to_string()
}

/// Every recorded input for `event`, as Claude Code sent it: the recording's own `at` and
/// `probe` labels removed.
fn recorded(event: &str) -> Vec<Value> {
    RECORDED_HOOKS
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["hook_event_name"] == event)
        .map(|mut row| {
            let object = row.as_object_mut().unwrap();
            object.remove("at");
            object.remove("probe");
            row
        })
        .collect()
}

fn is_a_subagents(payload: &Value) -> bool {
    payload.get("agent_id").is_some()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("muster-hooks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join("daemon");
        // With no daemon at the socket, a report that would be sent fails, and one `--unless`
        // leaves out succeeds having dialed nothing.
        let records = format!(
            "#!/bin/sh\ninput=$(cat)\ncase \" $* \" in *' --unless '*) printf '%s' \"$input\" | \
             MUSTER_DAEMON_SOCKET=\"$0.nowhere\" MUSTER_PANE=p1 '{}' \"$@\" >/dev/null 2>&1 && \
             exit 0 ;; esac\necho \"$*\" >> \"$0.asked\"\nprintf '%s' \"$input\" >> \"$0.stdin\"\n",
            muster_harness::built_daemon().display()
        );
        std::fs::write(&program, records).unwrap();
        std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        Self(directory)
    }

    fn program(&self) -> PathBuf {
        self.0.join("daemon")
    }

    /// What the daemon program was asked since the last call, one entry per run.
    fn asked(&self) -> Vec<String> {
        let path = self.0.join("daemon.asked");
        let asked = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        asked.lines().map(str::to_string).collect()
    }

    /// What the daemon program read on its stdin since the last call.
    fn read(&self) -> String {
        let path = self.0.join("daemon.stdin");
        let read = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        read
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(shell: &str, command: &str, daemon: Option<&Path>, payload: &Value) {
    let mut hook = Command::new(shell);
    hook.args(["-c", command])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "CLAUDE_PLUGIN_ROOT",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/claude/plugin"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(daemon) = daemon {
        hook.env("MUSTER_DAEMON", daemon);
    }
    let mut hook = hook.spawn().unwrap();
    hook.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    let output = hook.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{shell}: a hook never fails the turn");
}

fn shells() -> impl Iterator<Item = &'static str> {
    ["/bin/sh", "/bin/zsh"].into_iter().filter(|shell| Path::new(shell).exists())
}

/// A sub-agent's tool calls run the same hooks as the session's own, with an `agent_id`
/// added, and arrive while the parent has ended its turn and shows `Waiting for 1 background
/// agent`. Reported as the parent working, they hold its pane at working over a screen that
/// says it takes input.
#[test]
fn a_subagents_tool_call_says_nothing_about_its_parent() {
    let scratch = Scratch::new("subagent");
    for event in ["PostToolUse", "PostToolUseFailure"] {
        let command = command(event);
        // The recording holds no failures; a failed call carries the same fields as a finished
        // one, so its inputs are the recorded ones renamed.
        let payloads: Vec<Value> = recorded("PostToolUse")
            .into_iter()
            .map(|mut payload| {
                payload["hook_event_name"] = json!(event);
                payload
            })
            .collect();
        assert!(payloads.iter().any(is_a_subagents), "the recording has a sub-agent's call");
        assert!(payloads.iter().any(|payload| !is_a_subagents(payload)), "and the parent's own");
        for shell in shells() {
            for payload in &payloads {
                run(shell, &command, Some(&scratch.program()), payload);
                let expected: &[&str] = if is_a_subagents(payload) {
                    &[]
                } else {
                    &[
                        "report --unless /agent_id --agent claude --state working --read-messages at-work",
                    ]
                };
                assert_eq!(scratch.asked(), expected, "{shell}, {event}, {payload}");
            }
        }
    }
}

/// Claude Code 2.1.323 runs the compaction hooks for a sub-agent's compaction too, with its
/// `agent_id`. The session itself is not compacting then, so they report nothing, while the
/// session's own compaction still reports, named by the boundary its transcript records.
#[test]
fn a_subagents_compaction_says_nothing_about_its_parent() {
    let scratch = Scratch::new("compaction");
    // The session's own compaction leaves its boundary in its own transcript, which the
    // PostCompact hook names the compaction by.
    let transcript = scratch.0.join("session.jsonl");
    let boundary = "b7f1c2d4-0000-4000-8000-000000000001";
    // Written as the compaction happens, since the hook counts only a boundary from about then.
    let compacted = || {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let now = muster_core::diagnostics::clock::format_iso8601(
            i64::try_from(now.as_millis()).unwrap(),
        );
        let record = json!({
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": boundary,
            "timestamp": now,
        });
        std::fs::write(&transcript, format!("{record}\n")).unwrap();
    };
    let session = |event: &str| {
        json!({
            "hook_event_name": event,
            "session_id": "3ae927cb-2f4b-4a8e-9a51-6c1d0b7e2f10",
            "transcript_path": transcript.display().to_string(),
            "trigger": "auto",
        })
    };
    let subagents = |event: &str| {
        let mut payload = session(event);
        payload["agent_id"] = json!("a9e7b710705d7b985");
        payload["agent_type"] = json!("general-purpose");
        payload
    };
    for shell in shells() {
        let pre = command("PreCompact");
        run(shell, &pre, Some(&scratch.program()), &subagents("PreCompact"));
        assert_eq!(scratch.asked(), Vec::<String>::new(), "{shell}, PreCompact");
        run(shell, &pre, Some(&scratch.program()), &session("PreCompact"));
        assert_eq!(
            scratch.asked(),
            ["report --unless /agent_id --agent claude --compacting"],
            "{shell}"
        );
        scratch.read();

        let post = command("PostCompact");
        run(shell, &post, Some(&scratch.program()), &subagents("PostCompact"));
        assert_eq!(scratch.asked(), Vec::<String>::new(), "{shell}, PostCompact");
        compacted();
        run(shell, &post, Some(&scratch.program()), &session("PostCompact"));
        let reported =
            format!("report --agent claude --context-compacted --context-change-id {boundary}");
        assert_eq!(scratch.asked(), [reported], "{shell}");
    }
}

/// Merged into settings, as the README offers, a hook has no `CLAUDE_PLUGIN_ROOT`: with the
/// plugin's directory put in its place, `PostCompact` reports as the plugin does, and left as it
/// is, it says why it cannot on stderr and lets the turn go on.
#[test]
fn post_compact_runs_from_settings_with_the_plugins_path_in_place() {
    let scratch = Scratch::new("settings");
    let transcript = scratch.0.join("session.jsonl");
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let at = i64::try_from(at.as_millis()).unwrap();
    std::fs::write(
        &transcript,
        format!(
            "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"uuid\":\"b1\",\
             \"timestamp\":\"{}\"}}\n",
            muster_core::diagnostics::clock::format_iso8601(at)
        ),
    )
    .unwrap();
    let payload = json!({ "hook_event_name": "PostCompact", "transcript_path": transcript });
    let in_settings = |command: &str| {
        let mut hook = Command::new("/bin/sh")
            .args(["-c", command])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("MUSTER_DAEMON", scratch.program())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
        let output = hook.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0), "a hook never fails the turn");
        String::from_utf8(output.stderr).unwrap()
    };

    let said = in_settings(&command("PostCompact"));
    assert!(said.contains("CLAUDE_PLUGIN_ROOT is unset"), "{said}");
    assert_eq!(scratch.asked(), Vec::<String>::new());

    let plugin = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/claude/plugin");
    let placed = command("PostCompact").replace("${CLAUDE_PLUGIN_ROOT}", plugin);
    assert_eq!(in_settings(&placed), "");
    assert_eq!(
        scratch.asked(),
        ["report --agent claude --context-compacted --context-change-id b1"]
    );
}

/// A string value of the session's own that ends in `"agent_id`, such as a directory named so or
/// a compaction summary, is not the field: the hooks that skip a sub-agent's input still report.
#[test]
fn a_value_ending_in_the_fields_name_still_reports() {
    let scratch = Scratch::new("value");
    let reports = [
        ("PreCompact", "report --unless /agent_id --agent claude --compacting"),
        (
            "PostToolUse",
            "report --unless /agent_id --agent claude --state working --read-messages at-work",
        ),
        (
            "PostToolUseFailure",
            "report --unless /agent_id --agent claude --state working --read-messages at-work",
        ),
    ];
    for (event, reported) in reports {
        let payloads = [
            json!({ "hook_event_name": event, "cwd": "/tmp/x\"agent_id" }),
            json!({ "hook_event_name": event, "compact_summary": "it said \"agent_id" }),
        ];
        for shell in shells() {
            for payload in &payloads {
                run(shell, &command(event), Some(&scratch.program()), payload);
                assert_eq!(scratch.asked(), [reported], "{shell}, {payload}");
                scratch.read();
            }
        }
    }
}

/// Text that happens to say `agent_id` inside a tool's output is escaped in the JSON, so it
/// does not read as the field.
#[test]
fn a_parents_tool_output_mentioning_agent_id_still_reports() {
    let scratch = Scratch::new("quoted");
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_response": { "stdout": "{\"agent_id\": \"a9e7b710705d7b985\"}" },
    });
    for shell in shells() {
        run(shell, &command("PostToolUse"), Some(&scratch.program()), &payload);
        assert_eq!(
            scratch.asked(),
            ["report --unless /agent_id --agent claude --state working --read-messages at-work"],
            "{shell}"
        );
    }
}

/// A sub-agent asking permission is still a dialog somebody has to answer.
#[test]
fn a_subagents_permission_request_still_reports_blocked() {
    let scratch = Scratch::new("permission");
    let payload = json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "agent_id": "a9e7b710705d7b985",
        "agent_type": "general-purpose",
    });
    for shell in shells() {
        run(shell, &command("PermissionRequest"), Some(&scratch.program()), &payload);
        assert_eq!(scratch.asked(), ["report --agent claude --state blocked"], "{shell}");
    }
}

#[test]
fn the_working_hooks_do_nothing_outside_a_muster_pane() {
    let payload = json!({"hook_event_name": "PostToolUse", "tool_name": "Bash"});
    for shell in shells() {
        for event in ["PostToolUse", "PostToolUseFailure"] {
            run(shell, &command(event), None, &payload);
        }
    }
}
