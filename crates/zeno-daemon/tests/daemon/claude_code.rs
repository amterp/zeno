//! The Claude Code statusline in `extras/harnesses/claude/plugin/`, run as Claude Code runs it. Its hooks,
//! and every other harness's, are `harness_hooks`'.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::support::*;

const STATUSLINE: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/claude/plugin/statusline.sh");

/// What Claude Code hands its statusline command, trailing newline and all.
const STATUS: &str = "{\"model\":{\"display_name\":\"Opus\"},\"context_window\":\
                      {\"used_percentage\":42,\"context_window_size\":100000,\
                      \"current_usage\":{\"input_tokens\":1000,\
                      \"cache_creation_input_tokens\":2500,\"cache_read_input_tokens\":40000,\
                      \"output_tokens\":500}},\"cost\":{\"total_cost_usd\":1.5}}\n";

fn run_statusline(daemon: &Daemon, path: &std::path::Path, pane: &str, status: &str) {
    let mut statusline = Command::new("/bin/sh")
        .args([STATUSLINE, "cat"])
        .env_clear()
        .env("PATH", path)
        .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .env("ZENO_PANE", pane)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("sh runs the statusline");
    statusline.stdin.take().unwrap().write_all(status.as_bytes()).unwrap();
    assert!(statusline.wait().unwrap().success());
}

fn zero_usage() -> serde_json::Value {
    serde_json::json!({
        "input_tokens": 0,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": 0,
    })
}

pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new(name: &str) -> Scratch {
        let path = std::env::temp_dir().join(format!("zeno-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the temp directory is writable");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Claude Code reads the statusline until every writer has closed its pipe, so a report still
/// running with the pipe open holds the line up for as long as the daemon takes to answer.
#[test]
fn a_daemon_that_never_answers_never_holds_the_statusline_up() {
    let scratch = Scratch::new("statusline");
    let reported = scratch.0.join("reported");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(&daemon, &format!("touch '{}'\nsleep 3\n", reported.display()));

    let started = Instant::now();
    let mut statusline = Command::new("/bin/sh")
        .args([STATUSLINE, "cat"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON", &daemon)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh runs the statusline");
    statusline.stdin.take().unwrap().write_all(STATUS.as_bytes()).unwrap();
    let output = statusline.wait_with_output().unwrap();
    let took = started.elapsed();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        STATUS,
        "the wrapped command gets Claude Code's input byte for byte"
    );
    assert!(took < Duration::from_secs(1), "the statusline took {took:?}");
    // A minute, because the fake daemon is a file macOS has never run, and it holds a new
    // executable's first run while it scans it: 23 s has been measured on a loaded machine.
    zeno_harness::until_within(
        "the report to run, without which this proved nothing",
        Duration::from_mins(1),
        || reported.exists(),
        || format!("{} was never touched", reported.display()),
    );
}

/// The statusline reports through the real `zeno-daemon report`, which reads Claude Code's JSON
/// itself: with no jq anywhere on the PATH, the pane still takes the context, model, effort and
/// cost, and the session's name - and a session that says it has no name leaves the pane's name
/// alone, while one whose model says no effort leaves the pane none.
#[test]
fn the_statusline_reports_the_session_with_no_jq_installed() {
    let scratch = Scratch::new("statusline-report");
    // Only what the script runs besides the report: `cat`.
    let bin = scratch.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink("/bin/cat", bin.join("cat")).unwrap();
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let run = |status: &str| run_statusline(&daemon, &bin, "p1", status);
    let pane = |control: &mut Control| {
        snapshot(control).panes.into_iter().find(|record| record.pane == "p1").unwrap()
    };

    let effort = "\"effort\":{\"level\":\"high\"}";
    run(&STATUS.replace("{\"model\"", &format!("{{\"session_name\":\"🤖 A\",{effort},\"model\"")));
    let named = until_some("the report to land", || {
        let record = pane(&mut control);
        record
            .facts
            .as_ref()
            .is_some_and(|facts| facts.context_used == Some(43.5))
            .then_some(record)
    });
    let facts = named.facts.unwrap();
    assert_eq!(
        (facts.context_tokens, facts.model.as_deref(), facts.effort.as_deref(), facts.cost_usd),
        (Some(43_500), Some("Opus"), Some("high"), Some(1.5))
    );
    assert_eq!(named.name.as_deref(), Some("🤖 A"), "the pane took the session's name");

    run(&STATUS.replace("40000", "46500"));
    let unnamed = until_some("the second report to land", || {
        let record = pane(&mut control);
        record
            .facts
            .as_ref()
            .is_some_and(|facts| facts.context_used == Some(50.0))
            .then_some(record)
    });
    assert_eq!(unnamed.name.as_deref(), Some("🤖 A"), "no name took the pane's away");
    assert_eq!(unnamed.facts.unwrap().effort, None, "no effort left the last one standing");
}

#[test]
fn the_statusline_leaves_context_unknown_until_claude_reports_usage() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let scratch = Scratch::new("statusline-resumed");
    let transcript = scratch.0.join("resumed.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"assistant\",\"message\":{\"usage\":{\"cache_read_input_tokens\":600000}}}\n",
    )
    .unwrap();

    let path = std::path::Path::new("/usr/bin:/bin");
    for (pane, session, transcript, current_usage) in [
        ("p1", "resumed", transcript.clone(), zero_usage()),
        ("p2", "resumed", transcript, serde_json::Value::Null),
        ("p3", "fresh", scratch.0.join("fresh.jsonl"), zero_usage()),
    ] {
        make(&mut control, create(pane, in_new_tab(&format!("tab-{pane}"))));
        let status = serde_json::json!({
            "session_id": session,
            "transcript_path": transcript,
            "model": {"display_name": "Opus"},
            "context_window": {
                "used_percentage": 0,
                "context_window_size": 1_000_000,
                "total_input_tokens": 0,
                "total_output_tokens": 0,
                "current_usage": current_usage,
            },
        });
        run_statusline(&daemon, path, pane, &status.to_string());
        let facts = until_some("the initial statusline to report", || {
            snapshot(&mut control).panes.into_iter().find(|record| record.pane == pane)?.facts
        });
        assert_eq!(facts.context_window_tokens, Some(1_000_000));
        assert_eq!((facts.context_used, facts.context_tokens), (None, None), "{pane}");

        let mut measured = status;
        measured["context_window"]["current_usage"] =
            serde_json::json!({"input_tokens": 2_000, "cache_read_input_tokens": 600_000});
        run_statusline(&daemon, path, pane, &measured.to_string());
        let facts = until_some("the next turn's usage to report", || {
            let facts = snapshot(&mut control)
                .panes
                .into_iter()
                .find(|record| record.pane == pane)?
                .facts?;
            facts.context_tokens.is_some().then_some(facts)
        });
        assert_eq!((facts.context_used, facts.context_tokens), (Some(60.2), Some(602_000)));
    }
}

/// `/clear` starts a session with a new id, whose statusline JSON says nothing of its context
/// until its first message. The statusline names the session its context belongs to, so the pane
/// forgets the last session's context and cost rather than keeping them as unknown.
#[test]
fn the_statusline_forgets_a_sessions_context_once_it_names_another() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let run = |status: &str| {
        run_statusline(&daemon, std::path::Path::new("/usr/bin:/bin"), "p1", status);
    };
    let facts = |control: &mut Control| {
        let record = snapshot(control).panes.into_iter().find(|record| record.pane == "p1");
        record.unwrap().facts.unwrap_or_default()
    };

    run(&STATUS.replace("{\"model\"", "{\"session_id\":\"before\",\"model\""));
    until_some("the first session's report to land", || {
        (facts(&mut control).context_used == Some(43.5)).then_some(())
    });

    let cleared = serde_json::json!({
        "session_id": "after",
        "model": {"display_name": "Sonnet"},
        "context_window": {
            "used_percentage": 0,
            "context_window_size": 100_000,
            "current_usage": zero_usage(),
        },
    })
    .to_string();
    run(&cleared);
    let after = until_some("the new session's report to land", || {
        let facts = facts(&mut control);
        (facts.model.as_deref() == Some("Sonnet")).then_some(facts)
    });
    assert_eq!(
        (after.context_used, after.context_tokens, after.cost_usd),
        (None, None, None),
        "{after:?}"
    );

    // A run that started before the clear and lands after it puts the old context back, until
    // the next run, which names the new session again.
    run(&STATUS.replace("{\"model\"", "{\"session_id\":\"before\",\"model\""));
    until_some("the late report to land", || {
        (facts(&mut control).context_used == Some(43.5)).then_some(())
    });
    run(&cleared);
    until_some("the next report to forget it", || {
        (facts(&mut control).context_used.is_none()).then_some(())
    });
    let record = snapshot(&mut control).panes.into_iter().find(|record| record.pane == "p1");
    assert_eq!(record.unwrap().session, None, "the pane's session is not the statusline's");
}

/// After `/compact`, Claude Code keeps the same `session_id` while sending `current_usage: null`
/// until the next API turn. The statusline clears `context_tokens` so consumers do not keep
/// reading the pre-compaction token count.
#[test]
fn the_statusline_clears_context_tokens_when_current_usage_becomes_null_in_same_session() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let run = |status: &str| {
        run_statusline(&daemon, std::path::Path::new("/usr/bin:/bin"), "p1", status);
    };
    let facts = |control: &mut Control| {
        let record = snapshot(control).panes.into_iter().find(|record| record.pane == "p1");
        record.unwrap().facts.unwrap_or_default()
    };

    run(&STATUS.replace("{\"model\"", "{\"session_id\":\"same\",\"model\""));
    until_some("the pre-compact token count to land", || {
        (facts(&mut control).context_tokens == Some(43_500)).then_some(())
    });

    let post_compact = "{\"session_id\":\"same\",\"model\":{\"display_name\":\"Sonnet\"},\
                        \"context_window\":{\"used_percentage\":8,\"context_window_size\":100000,\
                        \"current_usage\":null}}\n";
    run(post_compact);
    let after = until_some("the post-compact statusline to land", || {
        let current = facts(&mut control);
        (current.model.as_deref() == Some("Sonnet")).then_some(current)
    });
    assert_eq!(after.context_tokens, None, "stale token count survived null current_usage");
    assert_eq!(after.context_window_tokens, Some(100_000), "the window is the model's");
}
