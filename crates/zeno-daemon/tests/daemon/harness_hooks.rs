//! The hooks each harness's wiring in `extras/` installs, run as the harness runs them: what each
//! event reports to the daemon owning the pane. A harness's hooks are the only way its own word
//! reaches Zeno, so every event a file names is pinned here, and every event that ends a turn
//! must report idle - an agent that declared a wait is moved on only by its own idle report.

use std::io::Write;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::Duration;

use super::claude_code::Scratch;
use crate::support::{daemon, proto, until_some};

pub(crate) fn legacy_report(socket: &Path) -> JoinHandle<proto::pane_request::Report> {
    use proto::connection::{receive, send};

    let listener = UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let mut stream =
            until_some("the hook to connect", || listener.accept().ok().map(|(stream, _)| stream));
        stream.set_nonblocking(false).unwrap();
        receive::<proto::Hello>(&mut stream).unwrap().unwrap();
        send(
            &mut stream,
            &proto::HelloAnswer {
                answer: Some(proto::hello_answer::Answer::Welcome(proto::Welcome {
                    protocol: Some(proto::Version { major: 1, minor: 18 }),
                    ..Default::default()
                })),
            },
        )
        .unwrap();
        let request = receive::<proto::Request>(&mut stream).unwrap().unwrap();
        let Some(proto::request::Service::Pane(proto::PaneRequest {
            request: Some(proto::pane_request::Request::Report(report)),
        })) = request.service
        else {
            panic!("expected a report, got {request:?}");
        };
        let mut answer = proto::Answer { id: request.id, ..Default::default() };
        answer.set_outcome(proto::Outcome::Done);
        send(
            &mut stream,
            &proto::ControlMessage {
                message: Some(proto::control_message::Message::Answer(answer)),
            },
        )
        .unwrap();
        report
    })
}

#[test]
fn a_hook_sends_its_session_id_without_provenance_to_an_older_daemon() {
    let scratch = daemon();
    let socket = scratch.root().join("report.sock");
    let old = legacy_report(&socket);
    let status = Command::new(env!("CARGO_BIN_EXE_zeno-daemon"))
        .env_clear()
        .env("ZENO_PANE", "p1")
        .env("ZENO_DAEMON_SOCKET", socket)
        .args([
            "report",
            "--agent",
            "fake",
            "--session-id",
            "s1",
            "--session-transcript",
            "/transcripts/session.jsonl",
            "--session-directory",
            "/work",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    let report = old.join().unwrap();
    assert_eq!(report.session.as_deref(), Some("s1"));
    assert!(report.session_transcript.is_none());
}

struct Harness {
    /// Its directory under `extras/`.
    extras: &'static str,
    hooks: &'static str,
    /// Each event its hooks answer, with the arguments `$ZENO_DAEMON` is run with, one after
    /// another where the event runs it more than once.
    reports: &'static [(&'static str, &'static str)],
    /// The events that end a turn.
    turn_ends: &'static [&'static str],
}

const CLAUDE_CODE: Harness = Harness {
    extras: "claude-code",
    hooks: include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../extras/harnesses/claude/plugin/hooks/hooks.json"
    )),
    reports: &[
        (
            "SessionStart",
            "[report][--clear][report][--agent][claude][--context-cleared][report][--agent]\
             [claude][--from][session-id=/session_id][session-start]",
        ),
        ("SubagentStart", "[report][--subagent-started]"),
        ("SubagentStop", "[report][--subagent-stopped]"),
        (
            "UserPromptSubmit",
            "[report][--agent][claude][--state][working][--waiting][]\
             [report][--agent][claude][--from][submitted-prompt=/prompt][--from]\
             [submitted-prompt-id=/prompt_id]",
        ),
        ("PreToolUse", "[report][--agent][claude][--from][accepted-prompt-id=/prompt_id]"),
        (
            "PostToolUse",
            "[report][--unless][/agent_id][--agent][claude][--state][working][--read-messages]\
             [at-work][--print-as][context:PostToolUse]",
        ),
        (
            "PostToolUseFailure",
            "[report][--unless][/agent_id][--agent][claude][--state][working][--read-messages]\
             [at-work][--print-as][context:PostToolUseFailure]",
        ),
        ("PermissionRequest", "[report][--agent][claude][--state][blocked]"),
        ("Notification", "[report][--agent][claude][--state][blocked]"),
        ("PreCompact", "[report][--unless][/agent_id][--agent][claude][--compacting]"),
        // Its script reports only a compaction the session's transcript records, which an
        // empty input names none of: `claude_code_hooks` and `context_changes` play it.
        ("PostCompact", ""),
        (
            "Stop",
            "[report][--agent][claude][--from][session-id=/session_id][--from]\
             [accepted-prompt-id=/prompt_id][--state][idle]",
        ),
        ("StopFailure", "[report][--agent][claude][--state][idle]"),
    ],
    turn_ends: &["Stop", "StopFailure"],
};

/// Codex has no `Notification`, and `Interrupt` is how a turn Esc ended says so: no `Stop`
/// follows it (docs/observations/codex-0.154.0.md).
const CODEX: Harness = Harness {
    extras: "codex",
    hooks: include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../extras/harnesses/codex/plugin/hooks/hooks.json"
    )),
    reports: &[
        ("SessionStart", "[report][--agent][codex][--clear][session-start]"),
        ("SubagentStart", "[report][--agent][codex][--subagent-started]"),
        ("SubagentStop", "[report][--agent][codex][--subagent-stopped]"),
        (
            "UserPromptSubmit",
            "[report][--agent][codex][--state][working][--waiting][][--read-messages][all]\
             [--print-as][context:UserPromptSubmit][report][--unless][/agent_id][--agent][codex]\
             [--from][submitted-prompt=/prompt][--from][submitted-prompt-id=/turn_id]",
        ),
        (
            "PreToolUse",
            "[report][--unless][/agent_id][--agent][codex][--from][accepted-prompt-id=/turn_id]",
        ),
        (
            "PostToolUse",
            "[report][--unless][/agent_id][--agent][codex][--state][working][--read-messages]\
             [at-work][--print-as][context:PostToolUse]",
        ),
        ("PermissionRequest", "[report][--agent][codex][--state][blocked]"),
        ("PreCompact", "[report][--unless][/agent_id][--agent][codex][--compacting]"),
        ("PostCompact", "[report][--unless][/agent_id][--agent][codex][--context-compacted]"),
        (
            "Stop",
            "[report][--unless][/agent_id][--agent][codex][--from][accepted-prompt-id=/turn_id]\
             [--state][idle]",
        ),
        ("Interrupt", "[report][--agent][codex][--state][idle]"),
    ],
    turn_ends: &["Stop", "Interrupt"],
};

const HARNESSES: [Harness; 2] = [CLAUDE_CODE, CODEX];

/// Each hook command the file gives `event`, in order.
fn commands(harness: &Harness, event: &str) -> Vec<String> {
    let hooks: serde_json::Value = serde_json::from_str(harness.hooks).unwrap();
    hooks["hooks"][event]
        .as_array()
        .unwrap_or_else(|| panic!("{}: no {event} hook", harness.extras))
        .iter()
        .flat_map(|group| group["hooks"].as_array().unwrap().iter())
        .map(|hook| hook["command"].as_str().unwrap().to_string())
        .collect()
}

/// The shells a harness may run a hook command in: `sh`, and the user's own, which on a Mac is
/// zsh - where an unquoted expansion is not split into words, as it is in `sh`. Codex runs its
/// hooks in the user's shell.
fn shells() -> Vec<&'static str> {
    ["/bin/sh", "/bin/zsh"].into_iter().filter(|shell| Path::new(shell).exists()).collect()
}

/// What `command` runs `$ZENO_DAEMON` with, bracketed per argument, in each of [`shells`],
/// which must agree; empty when it does not run it.
fn reported(command: &str, scratch: &Scratch) -> String {
    let said: Vec<String> =
        shells().iter().map(|shell| reported_in(shell, command, scratch)).collect();
    assert!(
        said.windows(2).all(|pair| pair[0] == pair[1]),
        "the shells disagree on {command}: {said:?}"
    );
    said.into_iter().next().unwrap_or_default()
}

fn reported_in(shell: &str, command: &str, scratch: &Scratch) -> String {
    let arguments = scratch.0.join("arguments");
    let _ = std::fs::remove_file(&arguments);
    let daemon = scratch.0.join("daemon");
    // Written aside and moved into place: a test waits for the file to appear, and a redirect
    // makes it before printf fills it.
    zeno_harness::write_script(
        &daemon,
        &format!("printf '[%s]' \"$@\" > '{0}.part' && mv '{0}.part' '{0}'\n", arguments.display()),
    );
    let mut hook = Command::new(shell);
    hook.args(["-c", command])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON", &daemon)
        .env(
            "CLAUDE_PLUGIN_ROOT",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/claude/plugin"),
        )
        .stdin(Stdio::null());
    let ran = zeno_harness::until_exit(&format!("the hook `{command}`"), &mut hook);
    assert!(ran.success(), "a hook never fails a session: {command}");
    std::fs::read_to_string(&arguments).unwrap_or_default()
}

#[test]
fn every_hook_reports_what_its_event_means_and_every_turn_end_reports_idle() {
    let scratch = Scratch::new("harness-hooks");
    for harness in &HARNESSES {
        let hooks: serde_json::Value = serde_json::from_str(harness.hooks).unwrap();
        let mut events: Vec<&str> =
            hooks["hooks"].as_object().unwrap().keys().map(String::as_str).collect();
        let mut pinned: Vec<&str> = harness.reports.iter().map(|(event, _)| *event).collect();
        events.sort_unstable();
        pinned.sort_unstable();
        assert_eq!(events, pinned, "{}: every event its hooks answer is pinned", harness.extras);
        for (event, expected) in harness.reports {
            let said: Vec<String> = commands(harness, event)
                .iter()
                .map(|command| reported(command, &scratch))
                .filter(|said| !said.is_empty())
                .collect();
            assert_eq!(said.concat(), *expected, "{}: {event}", harness.extras);
        }
        for event in harness.turn_ends {
            let idle = harness.reports.iter().find(|(reported, _)| reported == event);
            assert!(
                idle.is_some_and(|(_, said)| said.ends_with("[--state][idle]")),
                "{}: {event} ends a turn and does not report idle",
                harness.extras
            );
        }
    }
}

/// The hooks that leave a sub-agent's event out tell it by the hook input's own top-level
/// `agent_id`, run through the real `report`: a tool call whose input or result merely holds
/// that text is the session's own, and is reported.
#[test]
fn a_hook_leaves_out_a_sub_agents_event_and_never_the_sessions_own() {
    let scratch = Scratch::new("hooks-unless");
    let own = r#"{"session_id":"s1","tool_name":"Bash","tool_input":{"command":"rg '\"agent_id\":' ."},"tool_response":{"stdout":"\"agent_id\": \"a1\""}}"#;
    let sub_agent = r#"{"session_id":"s1","agent_id":"a1","trigger":"manual","turn_id":"t1","tool_name":"Bash","tool_input":{}}"#;
    let hooks = [
        (&CLAUDE_CODE, "PostToolUse"),
        (&CLAUDE_CODE, "PostToolUseFailure"),
        (&CLAUDE_CODE, "PreCompact"),
        (&CODEX, "PostToolUse"),
        (&CODEX, "PostCompact"),
    ];
    for (at, (harness, event)) in hooks.into_iter().enumerate() {
        let command = &commands(harness, event)[0];
        let socket = scratch.0.join(format!("own-{at}.sock"));
        let report = legacy_report(&socket);
        run_hook(command, own, &socket);
        let report = report.join().unwrap();
        assert!(
            !report.harness.is_empty(),
            "{}: {event} reported nothing of its own",
            harness.extras
        );

        let socket = scratch.0.join(format!("sub-{at}.sock"));
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        run_hook(command, sub_agent, &socket);
        assert!(
            listener.accept().is_err(),
            "{}: {event} reported a sub-agent's event as the session's",
            harness.extras
        );
    }
}

#[test]
fn codex_marks_only_its_own_manual_compaction_as_ended() {
    let scratch = Scratch::new("codex-manual-compact");
    let command = &commands(&CODEX, "PostCompact")[0];
    for (index, trigger) in [Some("manual"), Some("auto"), None].into_iter().enumerate() {
        let socket = scratch.0.join(format!("event-{index}.sock"));
        let report = legacy_report(&socket);
        let mut hook = serde_json::json!({ "turn_id": "compaction-turn" });
        if let Some(trigger) = trigger {
            hook["trigger"] = serde_json::json!(trigger);
        }
        run_hook(command, &hook.to_string(), &socket);
        let report = report.join().unwrap();
        assert_eq!(report.context_change(), proto::ContextChangeKind::Compacted);
        assert_eq!(report.state, None, "{trigger:?}");
        if trigger == Some("manual") {
            assert_eq!(report.facts.get("compacting").map(String::as_str), Some("false"));
            assert_eq!(report.context_change_id.as_deref(), Some("compaction-turn"));
        } else {
            assert!(!report.facts.contains_key("compacting"), "{trigger:?}");
        }
    }
}

/// Runs a hook command as its harness does, with `input` on stdin and the real `report` behind
/// `$ZENO_DAEMON`, reporting to whatever listens at `socket`.
fn run_hook(command: &str, input: &str, socket: &Path) {
    let mut hook = Command::new("/bin/sh")
        .args(["-c", command])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
        .env("ZENO_DAEMON_SOCKET", socket)
        .env("ZENO_PANE", "p1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    hook.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    assert!(hook.wait().unwrap().success(), "a hook never fails a session: {command}");
}

/// What the SessionStart hook with no matcher prints, which the harness adds to the session's
/// context, when run in an environment holding `variables`.
fn session_start_context(harness: &Harness, variables: &[(&str, &str)]) -> String {
    let hooks: serde_json::Value = serde_json::from_str(harness.hooks).unwrap();
    let groups = hooks["hooks"]["SessionStart"].as_array().expect("a SessionStart hook");
    let every_session = groups.iter().find(|group| group.get("matcher").is_none());
    let command = every_session.expect("one for every session")["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let ran = Command::new("/bin/sh")
        .args(["-c", &command])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    assert!(ran.status.success(), "the hook never fails a session");
    String::from_utf8(ran.stdout).unwrap()
}

/// An agent in a Zeno pane is told, in one line, how to say it is waiting on its own work.
/// Nowhere else: the line costs every session some context, and outside Zeno it means nothing.
/// The line also says a wait for a message or a person is just ending the turn: an agent that
/// declared one read `waiting`, and a `pane wait --until idle` on it never returned. Codex is
/// also told to name the process it waits on, since nothing else wakes it when that ends.
#[test]
fn only_a_session_in_a_zeno_pane_is_told_how_to_say_it_is_waiting() {
    let in_a_pane = [("ZENO_PANE", "p1"), ("ZENO_DAEMON", "/bin/true")];
    let first = session_start_context(&HARNESSES[0], &in_a_pane);
    for harness in &HARNESSES {
        let told = session_start_context(harness, &in_a_pane);
        assert_eq!(told.lines().count(), 1, "{}: {told}", harness.extras);
        assert!(told.contains("report --waiting"), "{}: {told}", harness.extras);
        assert_eq!(
            told.contains("--until-exits"),
            harness.extras == "codex",
            "{}: only Codex, which nothing wakes when its job ends, is told to wait on the job \
             itself: {told}",
            harness.extras
        );
        assert!(told.contains("--until-time"), "{}: {told}", harness.extras);
        assert!(
            told.contains("to wait for a message or a person, just end your turn"),
            "{}: {told}",
            harness.extras
        );
        assert!(
            told.starts_with(first.trim_end()),
            "{} is told something else first: {told}",
            harness.extras
        );
        assert_eq!(session_start_context(harness, &[("ZENO_DAEMON", "/bin/true")]), "");
        assert_eq!(session_start_context(harness, &[]), "");
    }
}

/// The tail of a Codex 0.154.0 rollout transcript: two token counts with an answer between them.
const ROLLOUT_TAIL: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/codex-0.154.0/rollout-tail.jsonl");

/// What a Codex 0.166.0 rollout transcript records as a turn starts, at medium effort.
const TURN_CONTEXT: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/codex-0.166.0/turn-context.jsonl");

/// Codex has no statusline, so its hooks read how full its context is from the last token count
/// in its transcript: the tokens in the context and the model's whole window, from which the
/// report works out the percent. The last of the tail's counts is 19,313 tokens of 258,400.
/// Once a turn ends they also report the effort its model ran at, which only the turn's opening
/// context in the transcript says.
#[test]
fn codexs_hooks_report_its_context_from_its_transcripts_last_token_count() {
    let scratch = Scratch::new("codex-context");
    let arguments = scratch.0.join("arguments");
    let daemon = scratch.0.join("daemon");
    // Written aside and moved into place: a test waits for the file to appear, and a redirect
    // makes it before printf fills it.
    zeno_harness::write_script(
        &daemon,
        &format!("printf '[%s]' \"$@\" > '{0}.part' && mv '{0}.part' '{0}'\n", arguments.display()),
    );
    // A turn's context opens it, far from the transcript's tail once the turn has run tools.
    let transcript = scratch.0.join("rollout.jsonl");
    let turn = std::fs::read_to_string(TURN_CONTEXT).unwrap();
    std::fs::write(&transcript, turn + &std::fs::read_to_string(ROLLOUT_TAIL).unwrap()).unwrap();
    let input = serde_json::json!({ "transcript_path": transcript, "model": "gpt-5.6-luna" });
    for (event, shell) in ["PostToolUse", "Stop"]
        .into_iter()
        .flat_map(|event| shells().into_iter().map(move |shell| (event, shell)))
    {
        let context = commands(&CODEX, event)
            .into_iter()
            .find(|command| command.contains("token_count"))
            .unwrap_or_else(|| panic!("no {event} hook reads the context"));
        let _ = std::fs::remove_file(&arguments);
        let mut hook = Command::new(shell)
            .args(["-c", &context])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", &daemon)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        assert!(hook.wait().unwrap().success(), "a hook never fails a session");
        zeno_harness::until(
            "the context report",
            || arguments.exists(),
            || format!("{event}: nothing reported"),
        );
        let said = std::fs::read_to_string(&arguments).unwrap();
        let counts =
            "[report][--agent][codex][--context-window-tokens][258400][--context-tokens][19313]";
        assert!(said.starts_with(counts), "{event} in {shell}: {said}");
        // The effort changes only between turns, so it is read once a turn ends rather than
        // after every tool call.
        let model = if event == "Stop" {
            "[--model][gpt-5.6-luna][--effort][medium]"
        } else {
            "[--model][gpt-5.6-luna]"
        };
        assert!(said.ends_with(model), "{event} in {shell}: {said}");
    }
}

#[test]
fn nested_codex_hooks_cannot_replace_the_panes_model_and_context() {
    use crate::support::{Daemon, create, in_new_tab, make, snapshot, until_file};

    let daemon = Daemon::start_detecting_as("codex", &[]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let context = commands(&CODEX, "PostToolUse")
        .into_iter()
        .find(|command| command.contains("token_count"))
        .unwrap();
    let report = daemon.root().join("report");
    let receipt = daemon.root().join("report-exit");
    zeno_harness::write_script(
        &report,
        &format!(
            "\"$REAL_DAEMON\" \"$@\"\nprintf '%s' \"$?\" > '{0}.part'\nmv '{0}.part' '{0}'\n",
            receipt.display()
        ),
    );
    let run = |mode: &str, model: &str, transcript: &str| {
        let hook = daemon.root().join("hook");
        let input = daemon.root().join("hook-input");
        let payload = serde_json::json!({"transcript_path": transcript, "model": model});
        std::fs::write(&input, payload.to_string()).unwrap();
        zeno_harness::write_script(
            &hook,
            &format!(
                "export REAL_DAEMON=\"$ZENO_DAEMON\" ZENO_DAEMON='{}'\n\
                 exec < '{}'\n{context}\n",
                report.display(),
                input.display(),
            ),
        );
        daemon.type_into("p1", &format!("{mode} {}", hook.display()));
        until_file(&receipt, "the real daemon to answer the report");
        let status = std::fs::read_to_string(&receipt).unwrap();
        std::fs::remove_file(&receipt).unwrap();
        status
    };
    assert_eq!(run("hook-run", "parent-model", ROLLOUT_TAIL), "0");
    let parent = snapshot(&mut control).panes.remove(0).facts.unwrap();
    assert_eq!(parent.model.as_deref(), Some("parent-model"));
    assert_eq!(parent.context_tokens, Some(19_313));

    assert_eq!(run("nested-run", "child-model", ROLLOUT_COMPACTED), "1");
    let after = snapshot(&mut control).panes.remove(0).facts.unwrap();
    assert_eq!(after.model, parent.model);
    assert_eq!(after.context_tokens, parent.context_tokens);
}

/// A Codex 0.167.0 rollout around a `/compact`: the count before it, the compaction, and the
/// count Codex writes for what the compaction left, 30,291 tokens of 475,000.
const ROLLOUT_COMPACTED: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/codex-0.167.0/rollout-compacted.jsonl");

/// No turn ends after a `/compact`, so `PostCompact` reports the context the compaction left,
/// from the count after it rather than the one before, which the window would otherwise go on
/// showing until the next turn.
#[test]
fn codexs_post_compact_hook_reports_the_context_the_compaction_left() {
    let scratch = Scratch::new("codex-compacted");
    let arguments = scratch.0.join("arguments");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(
        &daemon,
        &format!("printf '[%s]' \"$@\" > '{0}.part' && mv '{0}.part' '{0}'\n", arguments.display()),
    );
    let transcript = scratch.0.join("rollout.jsonl");
    std::fs::copy(ROLLOUT_COMPACTED, &transcript).unwrap();
    let input =
        serde_json::json!({ "transcript_path": transcript, "hook_event_name": "PostCompact" });
    let context = commands(&CODEX, "PostCompact")
        .into_iter()
        .find(|command| command.contains("token_count"))
        .expect("a PostCompact hook reads the context");
    for shell in shells() {
        let _ = std::fs::remove_file(&arguments);
        let mut hook = Command::new(shell)
            .args(["-c", &context])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", &daemon)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        assert!(hook.wait().unwrap().success(), "a hook never fails a session");
        zeno_harness::until(
            "the context report",
            || arguments.exists(),
            || format!("{shell}: nothing reported"),
        );
        let said = std::fs::read_to_string(&arguments).unwrap();
        let counts =
            "[report][--agent][codex][--context-window-tokens][475000][--context-tokens][30291]";
        assert_eq!(said, counts, "{shell}");
    }
}

/// Resuming Codex needs the session id its hooks are handed. `SessionStart` passes its input to
/// the daemon to read that id, needing no jq and saying nothing to the model.
#[test]
fn codexs_session_start_reports_its_session_id() {
    let scratch = Scratch::new("codex-session-id");
    let arguments = scratch.0.join("arguments");
    let given = scratch.0.join("stdin");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(
        &daemon,
        &format!(
            "printf '[%s]' \"$@\" >> '{}'\ncat > '{}'\n",
            arguments.display(),
            given.display()
        ),
    );
    let input = serde_json::json!({ "session_id": "019a-b c", "source": "startup" });
    let reporting = commands(&CODEX, "SessionStart")
        .into_iter()
        .find(|command| command.contains("session-id"))
        .expect("a SessionStart hook reports the session's id");
    for shell in shells() {
        let _ = std::fs::remove_file(&arguments);
        let mut hook = Command::new(shell)
            .args(["-c", &reporting])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", &daemon)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let output = hook.wait_with_output().unwrap();
        assert!(output.status.success(), "a hook never fails a session");
        assert!(output.stdout.is_empty(), "{shell}: what it prints reaches the model");
        let said = std::fs::read_to_string(&arguments).unwrap_or_default();
        assert_eq!(
            said, "[report][--agent][codex][--from][session-id=/session_id][--session-started]",
            "in {shell}"
        );
        let handed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&given).unwrap()).unwrap();
        assert_eq!(handed, input, "in {shell}: the daemon reads the id from the hook's input");
    }
}

/// Claude Code's session is resumed after a restart by its id, which only its hooks are handed:
/// `SessionStart`, on every source a session starts from, has the report read it from the hook's
/// input, so the hook needs no JSON tool, and says nothing to the model doing so.
const CLAUDE_PROMPTS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../corpus/claude-code-2.1.336/prompt-hooks.jsonl"
));

const CLAUDE_MID_TURN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../corpus/claude-code-2.1.336/mid-turn-prompt.jsonl"
));

/// Answers every report sent to `socket` as done, keeping each in the order it came.
fn reports_kept(
    socket: &Path,
) -> std::sync::Arc<std::sync::Mutex<Vec<proto::pane_request::Report>>> {
    use proto::connection::{receive, send};

    let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = UnixListener::bind(socket).unwrap();
    let keeping = std::sync::Arc::clone(&kept);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            receive::<proto::Hello>(&mut stream).unwrap().unwrap();
            let welcome = proto::Welcome {
                protocol: Some(zeno_daemon_proto::version::PROTOCOL),
                ..Default::default()
            };
            let answer =
                proto::HelloAnswer { answer: Some(proto::hello_answer::Answer::Welcome(welcome)) };
            send(&mut stream, &answer).unwrap();
            let request = receive::<proto::Request>(&mut stream).unwrap().unwrap();
            let Some(proto::request::Service::Pane(proto::PaneRequest {
                request: Some(proto::pane_request::Request::Report(report)),
            })) = request.service
            else {
                panic!("expected a report, got {request:?}");
            };
            keeping.lock().unwrap().push(report);
            let mut answer = proto::Answer { id: request.id, ..Default::default() };
            answer.set_outcome(proto::Outcome::Done);
            let message = proto::ControlMessage {
                message: Some(proto::control_message::Message::Answer(answer)),
            };
            send(&mut stream, &message).unwrap();
        }
    });
    kept
}

/// Plays prompt, tool and stop payloads through the harness's shipped hooks and the
/// real `report`, and answers what reached the daemon, in order.
fn prompt_reports(
    harness: &Harness,
    recorded: &str,
    name: &str,
) -> Vec<proto::pane_request::Report> {
    let scratch = Scratch::new(name);
    let socket = scratch.0.join("daemon.sock");
    let kept = reports_kept(&socket);
    let mut played = 0;
    for line in recorded.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        let Some(event) = row["hook_event_name"].as_str() else { continue };
        if !["UserPromptSubmit", "PreToolUse", "Stop"].contains(&event) {
            continue;
        }
        if !harness.reports.iter().any(|(reported, _)| *reported == event) {
            continue;
        }
        for command in commands(harness, event) {
            let mut hook = Command::new("/bin/sh")
                .args(["-c", &command])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("ZENO_DAEMON", zeno_harness::built_daemon())
                .env("ZENO_DAEMON_SOCKET", &socket)
                .env("ZENO_PANE", "p1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let mut stdin = hook.stdin.take().unwrap();
            let _ = stdin.write_all(row.to_string().as_bytes());
            drop(stdin);
            assert!(hook.wait().unwrap().success(), "a hook never fails a session: {command}");
            played += 1;
        }
    }
    assert!(played > 0, "the recording played no hook");
    kept.lock().unwrap().clone()
}

fn submitted(reports: &[proto::pane_request::Report]) -> Vec<(String, String)> {
    reports
        .iter()
        .filter_map(|report| {
            Some((report.submitted_prompt.clone()?, report.submitted_prompt_id.clone()?))
        })
        .collect()
}

fn accepted(reports: &[proto::pane_request::Report]) -> Vec<&str> {
    reports.iter().filter_map(|report| report.accepted_prompt_id.as_deref()).collect()
}

/// Claude Code 2.1.336 handed a prompt that a second `UserPromptSubmit` hook blocked to Zeno's
/// prompt hook, and nothing after it; the prompt it let through ran a tool and stopped, and each
/// hook after its submission carried its id. Played through the shipped hooks, the blocked
/// prompt is reported submitted and never accepted, and the other accepted by its own id
/// (docs/observations/claude-code-2.1.336.md).
#[test]
fn claude_codes_hooks_report_a_blocked_prompt_submitted_and_never_accepted() {
    let reports = prompt_reports(&CLAUDE_CODE, CLAUDE_PROMPTS, "claude-prompts");
    let submitted = submitted(&reports);
    assert_eq!(submitted.len(), 2, "{reports:?}");
    let (blocked, through) = (&submitted[0], &submitted[1]);
    assert!(blocked.0.starts_with("BLOCKME"), "{submitted:?}");
    assert_ne!(blocked.1, through.1, "each prompt has an id of its own");
    let id = through.1.as_str();
    assert_eq!(accepted(&reports), [id, id], "its tool call, then its Stop");
}

/// A prompt typed while a turn runs is submitted under that turn's id, so nothing after it can
/// say whether a hook blocked it: which is why a wake typed at work carries no message.
#[test]
fn claude_code_submits_a_prompt_typed_mid_turn_under_the_running_turns_id() {
    let reports = prompt_reports(&CLAUDE_CODE, CLAUDE_MID_TURN, "claude-mid-turn");
    let submitted = submitted(&reports);
    assert_eq!(submitted.len(), 2, "{reports:?}");
    assert_eq!(submitted[0].1, submitted[1].1, "{submitted:?}");
    assert!(accepted(&reports).iter().all(|id| *id == submitted[0].1), "{reports:?}");
}

#[test]
fn codex_reports_acceptance_only_after_the_submitted_turn_runs() {
    let reports = prompt_reports(
        &CODEX,
        r#"{"hook_event_name":"UserPromptSubmit","turn_id":"blocked","prompt":"blocked prompt"}
{"hook_event_name":"UserPromptSubmit","turn_id":"tool","prompt":"use a tool"}
{"hook_event_name":"PreToolUse","turn_id":"tool","tool_name":"Bash"}
{"hook_event_name":"UserPromptSubmit","turn_id":"text","prompt":"reply in text"}
{"hook_event_name":"Stop","turn_id":"text","last_assistant_message":"done"}
{"hook_event_name":"PreToolUse","turn_id":"child","agent_id":"worker"}
{"hook_event_name":"Stop","turn_id":"child","agent_id":"worker"}
{"hook_event_name":"UserPromptSubmit","prompt":"older payload without an id"}
{"hook_event_name":"Stop"}"#,
        "codex-prompt-hooks",
    );
    assert_eq!(
        submitted(&reports),
        [
            ("blocked prompt".to_string(), "blocked".to_string()),
            ("use a tool".to_string(), "tool".to_string()),
            ("reply in text".to_string(), "text".to_string())
        ]
    );
    assert_eq!(accepted(&reports), ["tool", "text"]);
}

#[test]
fn claude_codes_session_start_reports_its_session_id() {
    let scratch = Scratch::new("claude-session-id");
    let arguments = scratch.0.join("arguments");
    let read = scratch.0.join("read");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(
        &daemon,
        &format!("printf '[%s]' \"$@\" >> '{}'\ncat > '{}'\n", arguments.display(), read.display()),
    );
    let input = serde_json::json!({ "session_id": "0199-a b", "source": "resume" }).to_string();
    let hooks: serde_json::Value = serde_json::from_str(CLAUDE_CODE.hooks).unwrap();
    let group = hooks["hooks"]["SessionStart"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group.to_string().contains("session-id=/session_id"))
        .expect("a SessionStart hook reports the session's id");
    assert!(
        group.get("matcher").is_none(),
        "every source a session starts from, resume among them"
    );
    let reporting = group["hooks"][0]["command"].as_str().unwrap().to_string();
    for shell in shells() {
        let _ = std::fs::remove_file(&arguments);
        let mut hook = Command::new(shell)
            .args(["-c", &reporting])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", &daemon)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let output = hook.wait_with_output().unwrap();
        assert!(output.status.success(), "a hook never fails a session");
        assert!(output.stdout.is_empty(), "{shell}: what it prints reaches the model");
        let said = std::fs::read_to_string(&arguments).unwrap_or_default();
        assert_eq!(said, "[report][--agent][claude][--from][session-id=/session_id]", "in {shell}");
        assert_eq!(std::fs::read_to_string(&read).unwrap(), input, "the hook's input reaches it");
    }
}

#[test]
fn claude_codes_session_start_exposes_the_report_error() {
    let reporting = commands(&CLAUDE_CODE, "SessionStart")
        .into_iter()
        .find(|command| command.contains("session-id=/session_id"))
        .expect("a SessionStart hook reports the session's id");
    for shell in shells() {
        let output = Command::new(shell)
            .args(["-c", &reporting])
            .env_clear()
            .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{shell}: a hook error would be drawn in the session"
        );
        assert!(output.stdout.is_empty(), "{shell}: stdout reaches the model");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("zeno-daemon report: --from and --unless read a JSON object"),
            "{stderr}"
        );
        assert!(stderr.contains("exited 2"), "{stderr}");
    }
}

/// Codex hands the model a hook's `additionalContext`, where a `PostToolUse` hook's exit 2 would
/// replace the tool's result (docs/observations/codex-0.154.0.md, section 7). Its hooks have the
/// report print that JSON for their event and pass what it prints straight through, whatever its
/// size, with no other program between the print and Codex.
#[test]
fn codexs_hooks_hand_what_they_read_to_the_model_as_context() {
    let scratch = Scratch::new("codex-messaging");
    let hooks: serde_json::Value = serde_json::from_str(CODEX.hooks).unwrap();
    let printed = scratch.0.join("printed");
    let arguments = scratch.0.join("arguments");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(
        &daemon,
        &format!(
            "echo \"$*\" >'{}'\ncat '{}' 2>/dev/null\n",
            arguments.display(),
            printed.display()
        ),
    );
    let run = |command: &str| {
        let ran = Command::new("/bin/sh")
            .args(["-c", command])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", &daemon)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(ran.status.success(), "a hook never fails a session: {command}");
        String::from_utf8(ran.stdout).unwrap()
    };
    for event in ["UserPromptSubmit", "PostToolUse"] {
        let command = hooks["hooks"][event][0]["hooks"][0]["command"].as_str().unwrap();
        let _ = std::fs::remove_file(&printed);
        assert_eq!(run(command), "", "{event}: something said with nothing unread");
        let asked = std::fs::read_to_string(&arguments).unwrap();
        assert!(asked.contains("--read-messages"), "{event}: {asked}");
        assert!(asked.contains(&format!("--print-as context:{event}")), "{event}: {asked}");
        // Past Linux's 128 KiB limit on one argument, which a message of up to 1 MiB may be.
        let long = format!("{{\"additionalContext\":\"{}\"}}\n", "x".repeat(200_000));
        std::fs::write(&printed, &long).unwrap();
        assert_eq!(run(command), long, "{event}: the report's print did not pass through whole");
    }
}

/// Claude Code cuts a hook's `additionalContext` past 10,000 characters to a preview and hands the
/// model all of what a hook wrote to stderr with exit 2, which it draws as an error
/// (docs/observations/claude-code-2.1.358.md, section 1).
#[test]
fn claude_codes_hooks_hand_over_as_context_what_fits_and_as_feedback_what_does_not() {
    let scratch = Scratch::new("claude-messaging");
    let printed = scratch.0.join("printed");
    let daemon = scratch.0.join("daemon");
    zeno_harness::write_script(&daemon, &format!("cat '{}' 2>/dev/null\n", printed.display()));
    for event in ["PostToolUse", "PostToolUseFailure"] {
        let command = &commands(&CLAUDE_CODE, event)[0];
        let run = || {
            let ran = Command::new("/bin/sh")
                .args(["-c", command])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                // Where the shell would count characters rather than bytes.
                .env("LC_ALL", "en_US.UTF-8")
                .env("ZENO_DAEMON", &daemon)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let said = |bytes| String::from_utf8(bytes).unwrap();
            (ran.status.code(), said(ran.stdout), said(ran.stderr))
        };
        let _ = std::fs::remove_file(&printed);
        assert_eq!(run(), (Some(0), String::new(), String::new()), "{event}: nothing unread");

        let fits = "x".repeat(10_000);
        std::fs::write(&printed, format!("{fits}\n")).unwrap();
        assert_eq!(run(), (Some(0), format!("{fits}\n"), String::new()), "{event}: fits");

        // Past Linux's 128 KiB limit on one argument, which a message of up to 1 MiB may be.
        for long in ["x".repeat(10_001), "x".repeat(200_000), "🤖".repeat(6_000)] {
            std::fs::write(&printed, format!("{long}\n")).unwrap();
            let length = long.len();
            assert_eq!(run(), (Some(2), String::new(), format!("{long}\n")), "{event}: {length}");
        }
    }
}

/// OpenCode's adapter is a plugin, JavaScript OpenCode loads into itself, so it is run here under
/// `node` rather than a shell, fed the events OpenCode 1.18.34 was recorded publishing.
const OPENCODE_PLUGIN: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/opencode/plugin/zeno.js");

/// Loads the plugin as OpenCode does, with a client that knows one model's context window, and
/// hands it each step in `events`, a JSON line each, waiting for each to be handled. A line with
/// `"shell_env": true` invokes the plugin's `shell.env` hook and appends the resulting
/// `ZENO_PANE_TOKEN` (or `<unset>`) to `process.argv[7]`.
const OPENCODE_DRIVER: &str = r#"
import { appendFileSync, readFileSync } from "node:fs";
const { Zeno } = await import(process.argv[2]);
const [eventsPath, saidPath, reportTokensPath, delegationsPath, shellOut, toolOut] = process.argv.slice(3);
const models = { "big-pickle": { limit: { context: 200000 } } };
const sessions = new Map();
const client = {
  config: { providers: async () => ({ data: { providers: [{ id: "opencode", models }] } }) },
  session: { get: async ({ path }) => ({ data: sessions.get(path.id) }) },
};
const initialEnvToken = Object.prototype.hasOwnProperty.call(process.env, "ZENO_PANE_TOKEN")
  ? process.env.ZENO_PANE_TOKEN
  : undefined;

let attempts = 0;
let minted = 0;
let nextReadMessages = "";
const failUntil = process.env.FAKE_MINT_FAIL_UNTIL ? Number(process.env.FAKE_MINT_FAIL_UNTIL) : 0;
const failOn = process.env.FAKE_MINT_FAIL_ON ? Number(process.env.FAKE_MINT_FAIL_ON) : 0;
const mintMode = process.env.FAKE_MINT_MODE ?? "";
const readMode = process.env.FAKE_READ_MODE ?? "";

const _zenoExec = async (_daemon, args, env, input) => {
  if (args[0] === "delegate" && args[1] === "mint") {
    attempts += 1;
    if (mintMode === "unsupported") {
      return {
        ok: false,
        stdout: "",
        stderr: "zeno-daemon delegate: the daemon speaks protocol 1.19, which cannot manage delegated attachments",
      };
    }
    if (failUntil > 0 && attempts <= failUntil) {
      return {
        ok: false,
        stdout: "",
        stderr: "zeno-daemon delegate: pane has no identified foreground agent",
      };
    }
    if (failOn > 0 && attempts === failOn) {
      return {
        ok: false,
        stdout: "",
        stderr: `zeno-daemon delegate: refused on attempt ${attempts}`,
      };
    }
    minted += 1;
    const tok = `mdt_fixture_${minted}`;
    appendFileSync(delegationsPath, `[delegate][mint]->${tok}\n`);
    return { ok: true, stdout: tok, stderr: "" };
  }
  if (args[0] === "delegate" && args[1] === "revoke") {
    const tok = Object.prototype.hasOwnProperty.call(env, "ZENO_PANE_TOKEN")
      ? env.ZENO_PANE_TOKEN
      : "<unset>";
    const rest = args.slice(2).map((a) => `[${a}]`).join("");
    appendFileSync(delegationsPath, `[delegate][revoke][token=${tok}]${rest}\n`);
    return { ok: true, stdout: "", stderr: "" };
  }
  const tok = Object.prototype.hasOwnProperty.call(env, "ZENO_PANE_TOKEN")
    ? env.ZENO_PANE_TOKEN
    : "<unset>";
  appendFileSync(reportTokensPath, `${tok}\n`);
  appendFileSync(saidPath, `${args.map((a) => `[${a}]`).join("")}${input ?? ""}\n`);
  if (args.includes("--read-messages")) {
    if (readMode === "unsupported") {
      return {
        ok: false,
        stdout: "",
        stderr: "zeno-daemon report: --read-messages is not an option",
      };
    }
    const delivered = nextReadMessages;
    nextReadMessages = "";
    return { ok: true, stdout: delivered, stderr: "" };
  }
  return { ok: true, stdout: "", stderr: "" };
};

const plugin = await Zeno({ client, _zenoExec });
for (const line of readFileSync(eventsPath, "utf8").split("\n").filter(Boolean)) {
  const item = JSON.parse(line);
  if (item.shell_env) {
    const output = { env: {} };
    await plugin["shell.env"]?.({ cwd: "/tmp", sessionID: item.sessionID }, output);
    const val = Object.prototype.hasOwnProperty.call(output.env, "ZENO_PANE_TOKEN")
      ? output.env.ZENO_PANE_TOKEN
      : "<unset>";
    appendFileSync(shellOut, `${item.sessionID ?? "<none>"}=${val}\n`);
  } else if (item.sessionInfo) {
    sessions.set(item.sessionInfo.id, item.sessionInfo);
  } else if (Object.prototype.hasOwnProperty.call(item, "next_messages")) {
    nextReadMessages = item.next_messages;
  } else if (item.tool_after) {
    const output = { title: "", metadata: {}, output: item.tool_after.output };
    await plugin["tool.execute.after"]?.(
      { tool: item.tool_after.tool ?? "bash", sessionID: item.tool_after.sessionID, callID: "call_1", args: {} },
      output,
    );
    appendFileSync(toolOut, `${JSON.stringify(output.output)}\n`);
  } else if (item.messages) {
    await plugin["experimental.chat.messages.transform"]?.({}, { messages: item.messages });
  } else {
    await plugin.event?.({ event: item });
  }
}
const finalEnvToken = Object.prototype.hasOwnProperty.call(process.env, "ZENO_PANE_TOKEN")
  ? process.env.ZENO_PANE_TOKEN
  : undefined;
if (finalEnvToken !== initialEnvToken) {
  throw new Error(`plugin mutated process.env.ZENO_PANE_TOKEN: ${initialEnvToken} -> ${finalEnvToken}`);
}
"#;

/// The events OpenCode 1.18.34 was recorded publishing, a JSON line each.
const TURNS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../corpus/opencode-1.18.34/plugin-events-turns.jsonl"
));
const SUBAGENT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../corpus/opencode-1.18.34/plugin-events-subagent.jsonl"
));

struct OpencodeRun {
    reports: Vec<String>,
    report_tokens: Vec<String>,
    delegations: Vec<String>,
    shell_env: Vec<String>,
    tool_outputs: Vec<serde_json::Value>,
}

/// Runs OpenCode's plugin against an in-process Node fake daemon runner that handles
/// `delegate mint`, `delegate revoke`, and `report`, recording every report, delegated token, and
/// `shell.env` result without spawning shell subprocesses.
fn run_opencode_plugin(
    name: &str,
    events: &str,
    in_a_pane: bool,
    extra_env: &[(&str, &str)],
) -> OpencodeRun {
    // A folder per run: the tests run at once, and each counts its own reports.
    let scratch = Scratch::new(&format!("opencode-{name}-{in_a_pane}"));
    let said = scratch.0.join("said");
    let report_tokens = scratch.0.join("report_tokens");
    let delegations = scratch.0.join("delegations");
    let shell_env = scratch.0.join("shell_env");
    let tool_out = scratch.0.join("tool_out");
    let driver = scratch.0.join("driver.mjs");
    std::fs::write(&driver, OPENCODE_DRIVER).unwrap();
    // As `.mjs`: OpenCode loads the `.js` as a module, and a node before 22 does so only by the
    // file's name, as Debian's 18 in the Linux suite's container does.
    let plugin = scratch.0.join("zeno.mjs");
    std::fs::copy(OPENCODE_PLUGIN, &plugin).unwrap();
    let events_file = scratch.0.join("events.jsonl");
    std::fs::write(&events_file, events).unwrap();
    let mut node = Command::new("node");
    node.arg(&driver)
        .arg(&plugin)
        .arg(&events_file)
        .arg(&said)
        .arg(&report_tokens)
        .arg(&delegations)
        .arg(&shell_env)
        .arg(&tool_out)
        .env_remove("ZENO_DAEMON")
        .env_remove("ZENO_PANE_TOKEN");
    if in_a_pane {
        node.env("ZENO_DAEMON", "/fake/zeno-daemon");
    }
    for (key, value) in extra_env {
        node.env(key, value);
    }
    let ran = node.output().unwrap_or_else(|error| {
        panic!(
            "node could not be run: {error}.\n  Impact: OpenCode's plugin is untested.\n  Fix: \
             install Node.js; the Linux suite's container has it (tools/linux-run/Dockerfile)."
        )
    });
    assert!(ran.status.success(), "the plugin failed: {}", String::from_utf8_lossy(&ran.stderr));
    let lines = |path: &Path| -> Vec<String> {
        std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
    };
    let tool_outputs =
        lines(&tool_out).into_iter().map(|line| serde_json::from_str(&line).unwrap()).collect();
    OpencodeRun {
        reports: lines(&said),
        report_tokens: lines(&report_tokens),
        delegations: lines(&delegations),
        shell_env: lines(&shell_env),
        tool_outputs,
    }
}

/// What OpenCode's plugin reports for `events`, a JSON line each, a line of bracketed arguments
/// per report, with `$ZENO_DAEMON` set or not. `name` keeps each test's run apart.
fn opencode_reports(name: &str, events: &str, in_a_pane: bool) -> Vec<String> {
    run_opencode_plugin(name, events, in_a_pane, &[]).reports
}

/// A turn, a refused permission and a turn ended with Esc, as OpenCode published them: each turn
/// reads working and ends idle, the permission prompt reads blocked until it is answered, and
/// each assistant message reports the tokens its context holds and the model's window.
#[test]
fn opencodes_plugin_reports_what_each_recorded_event_means() {
    assert_eq!(
        opencode_reports("turns", TURNS, true),
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_efa44b0b5ffejqYaVzzLoccB84]",
            "[report][--agent][opencode][--state][working]",
            "[report][--context-window-tokens][200000][--context-tokens][19545][--model][opencode/big-pickle][--cost-usd][0.0000]",
            "[report][--agent][opencode][--state][idle]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][blocked]",
            "[report][--agent][opencode][--state][working]",
            "[report][--context-window-tokens][200000][--context-tokens][19593][--model][opencode/big-pickle][--cost-usd][0.0000]",
            "[report][--agent][opencode][--state][idle]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][idle]",
        ]
    );
}

/// A sub-agent runs in a session of its own, which starts and goes idle inside the main
/// session's turn: reported, it would read the pane idle while its agent works. Only what it
/// spends counts.
#[test]
fn opencodes_plugin_leaves_a_sub_agents_session_out() {
    assert_eq!(
        opencode_reports("subagent", SUBAGENT, true),
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_efa286cb7ffexqbZM4JCqf5tgd]",
            "[report][--agent][opencode][--state][working]",
            "[report][--cost-usd][0.0000]",
            "[report][--context-window-tokens][200000][--context-tokens][18550][--model][opencode/big-pickle][--cost-usd][0.0000]",
            "[report][--context-window-tokens][200000][--context-tokens][18552][--model][opencode/big-pickle][--cost-usd][0.0000]",
            "[report][--agent][opencode][--state][idle]",
        ]
    );
}

/// Outside a Zeno pane there is no daemon to tell, and the plugin hooks nothing.
#[test]
fn opencodes_plugin_does_nothing_outside_a_pane() {
    assert_eq!(opencode_reports("outside", TURNS, false), Vec::<String>::new());
}

#[test]
fn opencode_reports_the_saved_prompt_selected_for_the_current_session() {
    let events = [
        r#"{"sessionInfo":{"id":"ses_main"}}"#,
        r#"{"sessionInfo":{"id":"ses_child","parentID":"ses_main"}}"#,
        r#"{"messages":[{"info":{"role":"user","id":"msg_child","sessionID":"ses_child"},"parts":[{"type":"text","text":"child input"}]}]}"#,
        r#"{"messages":[{"info":{"role":"user","id":"msg_other","sessionID":"ses_other"},"parts":[{"type":"text","text":"another conversation"}]}]}"#,
        r#"{"messages":[{"info":{"role":"user","id":"msg_main","sessionID":"ses_main"},"parts":[{"type":"text","text":"[zeno] 🙂\nask about the build"},{"type":"text","text":"added by the harness","synthetic":true}]}]}"#,
        r#"{"messages":[{"info":{"role":"user","id":"msg_main","sessionID":"ses_main"},"parts":[{"type":"text","text":"[zeno] 🙂\nask about the build"}]}]}"#,
        r#"{"messages":[{"info":{"role":"user","id":"msg_next","sessionID":"ses_main"},"parts":[{"type":"text","text":"next prompt"}]}]}"#,
    ]
    .join("\n");
    let reports = opencode_reports("prompt-hooks", &events, true);
    let args = concat!(
        "[report][--agent][opencode][--from][submitted-prompt=/text]",
        "[--from][submitted-prompt-id=/id][--from][accepted-prompt-id=/id]"
    );
    let prompts: Vec<serde_json::Value> = reports
        .iter()
        .filter_map(|report| report.strip_prefix(args))
        .map(|body| serde_json::from_str(body).unwrap())
        .collect();
    assert_eq!(
        prompts,
        [
            serde_json::json!({"id":"msg_main","text":"[zeno] 🙂\nask about the build"}),
            serde_json::json!({"id":"msg_next","text":"next prompt"})
        ],
        "{reports:?}"
    );
}

/// A sub-agent's permission prompt holds the whole session up as the main session's does, and what
/// a sub-agent spends is the session's spend: those of its events count. Authored, in the shapes the
/// recordings show, since none recorded a sub-agent asking.
#[test]
fn opencodes_plugin_counts_a_sub_agents_permission_prompt_and_spend() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_main","info":{"id":"ses_main"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_main","status":{"type":"busy"}}}"#,
        r#"{"type":"session.created","properties":{"sessionID":"ses_child","info":{"id":"ses_child","parentID":"ses_main"}}}"#,
        r#"{"type":"permission.asked","properties":{"id":"per_1","sessionID":"ses_child"}}"#,
        r#"{"type":"permission.replied","properties":{"sessionID":"ses_child","requestID":"per_1","reply":"once"}}"#,
        r#"{"type":"message.updated","properties":{"info":{"id":"msg_c","sessionID":"ses_child","role":"assistant","tokens":{"total":9000},"cost":0.25,"modelID":"big-pickle","providerID":"opencode"}}}"#,
        r#"{"type":"session.idle","properties":{"sessionID":"ses_child"}}"#,
        r#"{"type":"message.updated","properties":{"info":{"id":"msg_m","sessionID":"ses_main","role":"assistant","tokens":{"total":20000},"cost":0.5,"modelID":"big-pickle","providerID":"opencode"}}}"#,
        r#"{"type":"session.idle","properties":{"sessionID":"ses_main"}}"#,
    ]
    .join("\n");
    assert_eq!(
        opencode_reports("subagent-asks", &events, true),
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_main]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][blocked]",
            "[report][--agent][opencode][--state][working]",
            "[report][--cost-usd][0.2500]",
            "[report][--context-window-tokens][200000][--context-tokens][20000][--model][opencode/big-pickle][--cost-usd][0.7500]",
            "[report][--agent][opencode][--state][idle]",
        ]
    );
}

/// Switching to an earlier session publishes no `session.created`; the first event of another
/// top-level session says the session changed, so its id is reported and the last one's spend is
/// not carried over.
#[test]
fn opencodes_plugin_follows_a_switch_to_another_session() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_a","info":{"id":"ses_a"}}}"#,
        r#"{"type":"message.updated","properties":{"info":{"id":"msg_a","sessionID":"ses_a","role":"assistant","tokens":{"total":20000},"cost":0.5,"modelID":"big-pickle","providerID":"opencode"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_b","status":{"type":"busy"}}}"#,
        r#"{"type":"message.updated","properties":{"info":{"id":"msg_b","sessionID":"ses_b","role":"assistant","tokens":{"total":20000},"cost":0.25,"modelID":"big-pickle","providerID":"opencode"}}}"#,
    ]
    .join("\n");
    assert_eq!(
        opencode_reports("switch", &events, true),
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_a]",
            "[report][--context-window-tokens][200000][--context-tokens][20000][--model][opencode/big-pickle][--cost-usd][0.5000]",
            "[report][--agent][opencode][--session-id][ses_b]",
            "[report][--agent][opencode][--state][working]",
            "[report][--context-window-tokens][200000][--context-tokens][20000][--model][opencode/big-pickle][--cost-usd][0.2500]",
        ]
    );
}

/// The plugin mints a delegated attachment token on startup, passes it to `report` and `shell.env`
/// (scoped to the active top-level session and its sub-agent children, never to unrelated
/// sessions), does not rotate for sub-agent sessions, and rotates on top-level session switches.
#[test]
fn opencodes_plugin_mints_rotates_and_scopes_shell_env_token() {
    let events = [
        r#"{"shell_env":true}"#,
        r#"{"type":"session.created","properties":{"sessionID":"ses_a","info":{"id":"ses_a"}}}"#,
        r#"{"type":"session.created","properties":{"sessionID":"ses_child","info":{"id":"ses_child","parentID":"ses_a"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_a"}"#,
        r#"{"shell_env":true,"sessionID":"ses_child"}"#,
        r#"{"shell_env":true,"sessionID":"ses_other"}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_b","status":{"type":"busy"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_b"}"#,
        r#"{"shell_env":true,"sessionID":"ses_a"}"#,
        r#"{"shell_env":true,"sessionID":"ses_child"}"#,
        r#"{"type":"session.created","properties":{"sessionID":"ses_c","info":{"id":"ses_c"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_c"}"#,
    ]
    .join("\n");
    let run = run_opencode_plugin("token-lifecycle", &events, true, &[]);
    assert_eq!(
        run.delegations,
        [
            "[delegate][mint]->mdt_fixture_1",
            "[delegate][mint]->mdt_fixture_2",
            "[delegate][mint]->mdt_fixture_3",
        ]
    );
    assert_eq!(
        run.report_tokens,
        [
            // ses_a: --clear, --session-id ses_a
            "mdt_fixture_1",
            "mdt_fixture_1",
            // switch to ses_b: --session-id ses_b, --state working
            "mdt_fixture_2",
            "mdt_fixture_2",
            // switch to ses_c: --clear, --session-id ses_c
            "mdt_fixture_3",
            "mdt_fixture_3",
        ]
    );
    assert_eq!(
        run.shell_env,
        [
            "<none>=mdt_fixture_1",
            "ses_a=mdt_fixture_1",
            "ses_child=mdt_fixture_1",
            "ses_other=<unset>",
            "ses_b=mdt_fixture_2",
            "ses_a=<unset>",
            "ses_child=<unset>",
            "ses_c=mdt_fixture_3",
        ]
    );
}

/// When an initial `delegate mint` fails transiently (e.g. before daemon detection settles), the
/// plugin omits `ZENO_PANE_TOKEN` rather than passing `""`, still delivers reports, and retries
/// on the next report or `shell.env`. When the daemon reports protocol incompatibility, it stops
/// retrying.
#[test]
fn opencodes_plugin_retries_after_transient_mint_failure_and_stops_when_unsupported() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_a","info":{"id":"ses_a"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_a","status":{"type":"busy"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_a"}"#,
    ]
    .join("\n");

    // Fail startup mint (#1) and first event mint (#2); succeed on second event (#3).
    let retried =
        run_opencode_plugin("mint-retry", &events, true, &[("FAKE_MINT_FAIL_UNTIL", "2")]);
    assert_eq!(retried.delegations, ["[delegate][mint]->mdt_fixture_1"]);
    assert_eq!(retried.report_tokens, ["<unset>", "<unset>", "mdt_fixture_1"]);
    assert_eq!(retried.shell_env, ["ses_a=mdt_fixture_1"]);

    // Unsupported older daemon: never mints, never passes empty string.
    let unsupported = run_opencode_plugin(
        "mint-unsupported",
        &events,
        true,
        &[("FAKE_MINT_MODE", "unsupported")],
    );
    assert!(unsupported.delegations.is_empty());
    assert_eq!(unsupported.report_tokens, ["<unset>", "<unset>", "<unset>"]);
    assert_eq!(unsupported.shell_env, ["ses_a=<unset>"]);
}

/// An externally supplied `ZENO_PANE_TOKEN` (for example from an `opencode attach` wrapper) is
/// passed as-is to reports and `shell.env`, with no `delegate mint` or `delegate revoke`.
#[test]
fn opencodes_plugin_uses_external_token_without_minting_or_revoking() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_a","info":{"id":"ses_a"}}}"#,
        r#"{"type":"session.created","properties":{"sessionID":"ses_b","info":{"id":"ses_b"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_b"}"#,
    ]
    .join("\n");
    let run =
        run_opencode_plugin("external-token", &events, true, &[("ZENO_PANE_TOKEN", "mdt_ext_1")]);
    assert!(run.delegations.is_empty());
    assert_eq!(run.report_tokens, ["mdt_ext_1", "mdt_ext_1", "mdt_ext_1", "mdt_ext_1"]);
    assert_eq!(run.shell_env, ["ses_b=mdt_ext_1"]);
}

/// If minting a replacement token fails during a top-level session switch, the plugin revokes the
/// previous token via `ZENO_PANE_TOKEN` (never CLI args) and clears it so the new session never
/// inherits the old session's token.
#[test]
fn opencodes_plugin_revokes_previous_token_if_switch_mint_fails() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_a","info":{"id":"ses_a"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_b","status":{"type":"busy"}}}"#,
        r#"{"shell_env":true,"sessionID":"ses_b"}"#,
    ]
    .join("\n");
    // Attempt 1 (startup) succeeds; attempt 2 (switch to ses_b) fails; attempt 3 (shell.env) succeeds.
    let run = run_opencode_plugin("switch-revoke", &events, true, &[("FAKE_MINT_FAIL_ON", "2")]);
    assert_eq!(
        run.delegations,
        [
            "[delegate][mint]->mdt_fixture_1",
            "[delegate][revoke][token=mdt_fixture_1]",
            "[delegate][mint]->mdt_fixture_2",
        ]
    );
    assert_eq!(run.report_tokens, ["mdt_fixture_1", "mdt_fixture_1", "<unset>", "<unset>"]);
    assert_eq!(run.shell_env, ["ses_b=mdt_fixture_2"]);
}

#[test]
fn opencodes_plugin_delivers_messages_in_tool_execute_after_and_skips_other_sessions() {
    let long =
        format!("--- crew #2 | lead ---\n{}\n--- end crew #2 | lead ---", "x".repeat(200_000));
    let events = [
        serde_json::json!({"type": "session.created", "properties": {"sessionID": "ses_main", "info": {"id": "ses_main"}}}),
        serde_json::json!({"type": "session.status", "properties": {"sessionID": "ses_main", "status": {"type": "busy"}}}),
        serde_json::json!({"next_messages": "--- crew #1 | lead ---\ntake the parser\n--- end crew #1 | lead ---"}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": "ok"}}),
        // Empty output gets the message directly without leading blank lines.
        serde_json::json!({"next_messages": "  indented line"}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": ""}}),
        // Nothing unread leaves output untouched.
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": "plain"}}),
        // Large message past 128 KiB passes through whole.
        serde_json::json!({"next_messages": long}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": "head"}}),
        // While a permission prompt is open, omit `--state working` so `blocked` stays intact.
        serde_json::json!({"type": "permission.asked", "properties": {"id": "per_1", "sessionID": "ses_main"}}),
        serde_json::json!({"next_messages": "while blocked"}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": "parallel"}}),
        serde_json::json!({"type": "permission.replied", "properties": {"sessionID": "ses_main", "requestID": "per_1", "reply": "once"}}),
        // Sub-agent, unrelated session, and non-string output never read messages.
        serde_json::json!({"type": "session.created", "properties": {"sessionID": "ses_child", "info": {"id": "ses_child", "parentID": "ses_main"}}}),
        serde_json::json!({"next_messages": "must stay for parent"}),
        serde_json::json!({"tool_after": {"sessionID": "ses_child", "output": "child"}}),
        serde_json::json!({"tool_after": {"sessionID": "ses_other", "output": "other"}}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": serde_json::Value::Null}}),
        serde_json::json!({"tool_after": {"sessionID": "ses_main", "output": "parent"}}),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect::<Vec<_>>()
    .join("\n");

    let run = run_opencode_plugin("tool-after", &events, true, &[]);
    assert_eq!(
        run.tool_outputs,
        [
            serde_json::json!(
                "ok\n\n--- crew #1 | lead ---\ntake the parser\n--- end crew #1 | lead ---"
            ),
            serde_json::json!("  indented line"),
            serde_json::json!("plain"),
            serde_json::json!(format!("head\n\n{long}")),
            serde_json::json!("parallel\n\nwhile blocked"),
            serde_json::json!("child"),
            serde_json::json!("other"),
            serde_json::Value::Null,
            serde_json::json!("parent\n\nmust stay for parent"),
        ]
    );
    assert_eq!(
        run.reports,
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_main]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
            "[report][--agent][opencode][--state][blocked]",
            "[report][--agent][opencode][--read-messages][at-work]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
        ]
    );
}

#[test]
fn opencodes_plugin_resolves_resumed_session_and_disables_reads_on_old_binary() {
    let resumed_events = [
        r#"{"sessionInfo":{"id":"ses_child","parentID":"ses_resumed"}}"#,
        r#"{"sessionInfo":{"id":"ses_resumed"}}"#,
        r#"{"next_messages":"for resumed parent"}"#,
        r#"{"tool_after":{"sessionID":"ses_child","output":"child"}}"#,
        r#"{"tool_after":{"sessionID":"ses_resumed","output":"parent"}}"#,
    ]
    .join("\n");
    let resumed = run_opencode_plugin("tool-after-resumed", &resumed_events, true, &[]);
    assert_eq!(
        resumed.tool_outputs,
        [serde_json::json!("child"), serde_json::json!("parent\n\nfor resumed parent")]
    );
    assert_eq!(resumed.reports, ["[report][--agent][opencode][--read-messages][at-work]"]);

    let old_events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_main","info":{"id":"ses_main"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_main","status":{"type":"busy"}}}"#,
        r#"{"tool_after":{"sessionID":"ses_main","output":"first"}}"#,
        r#"{"tool_after":{"sessionID":"ses_main","output":"second"}}"#,
        r#"{"type":"session.idle","properties":{"sessionID":"ses_main"}}"#,
    ]
    .join("\n");
    let old = run_opencode_plugin(
        "tool-after-old-binary",
        &old_events,
        true,
        &[("FAKE_READ_MODE", "unsupported")],
    );
    assert_eq!(old.tool_outputs, [serde_json::json!("first"), serde_json::json!("second")]);
    assert_eq!(
        old.reports,
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_main]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
            "[report][--agent][opencode][--state][idle]",
        ]
    );
}

/// Esc aborts a running tool after publishing `session.idle`, and OpenCode still fires
/// `tool.execute.after` for the aborted tool. Skipping reads while idle leaves `--now` posts
/// unread for the idle doorbell rather than marking them read with no active turn.
#[test]
fn opencodes_plugin_skips_tool_execute_after_reads_once_session_is_idle() {
    let events = [
        r#"{"type":"session.created","properties":{"sessionID":"ses_main","info":{"id":"ses_main"}}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_main","status":{"type":"busy"}}}"#,
        r#"{"type":"session.idle","properties":{"sessionID":"ses_main"}}"#,
        r#"{"next_messages":"must wait for doorbell or next turn"}"#,
        r#"{"tool_after":{"sessionID":"ses_main","output":"aborted"}}"#,
        r#"{"type":"session.status","properties":{"sessionID":"ses_main","status":{"type":"busy"}}}"#,
        r#"{"tool_after":{"sessionID":"ses_main","output":"next turn"}}"#,
    ]
    .join("\n");
    let run = run_opencode_plugin("tool-after-idle", &events, true, &[]);
    assert_eq!(
        run.tool_outputs,
        [
            serde_json::json!("aborted"),
            serde_json::json!("next turn\n\nmust wait for doorbell or next turn"),
        ]
    );
    assert_eq!(
        run.reports,
        [
            "[report][--clear]",
            "[report][--agent][opencode][--session-id][ses_main]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][idle]",
            "[report][--agent][opencode][--state][working]",
            "[report][--agent][opencode][--state][working][--read-messages][at-work]",
        ]
    );
}

/// Whatever `report` printed to stdout before timing out must still be handed to the model in
/// `output.output`: a message shown twice is better than one counted read and dropped.
#[test]
fn opencodes_plugin_delivers_stdout_printed_before_exec_timeout() {
    let scratch = Scratch::new("opencode-timeout-stdout");
    let plugin = scratch.0.join("zeno.mjs");
    std::fs::copy(OPENCODE_PLUGIN, &plugin).unwrap();
    let fake_daemon = scratch.0.join("fake-daemon");
    zeno_harness::write_script(
        &fake_daemon,
        "if [ \"$1\" = delegate ] && [ \"$2\" = mint ]; then printf 'mdt_timeout_1\\n'; exit 0; fi\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = --read-messages ]; then\n\
             printf -- '--- crew #1 | lead ---\\nprinted before hang\\n--- end crew #1 | lead ---\\n'\n\
             exec sleep 30\n\
           fi\n\
         done\n\
         exit 0\n",
    );
    let driver = scratch.0.join("driver.mjs");
    std::fs::write(
        &driver,
        r#"
import { writeFileSync } from "node:fs";
const { Zeno } = await import(process.argv[2]);
const outPath = process.argv[3];
const client = {
  config: { providers: async () => ({ data: { providers: [] } }) },
  session: { get: async () => ({}) },
};
const plugin = await Zeno({ client });
await plugin.event({
  event: { type: "session.created", properties: { sessionID: "ses_main", info: { id: "ses_main" } } },
});
await plugin.event({
  event: { type: "session.status", properties: { sessionID: "ses_main", status: { type: "busy" } } },
});
const output = { title: "", metadata: {}, output: "tool body" };
await plugin["tool.execute.after"](
  { tool: "bash", sessionID: "ses_main", callID: "call_1", args: {} },
  output,
);
writeFileSync(outPath, output.output);
"#,
    )
    .unwrap();
    let out_file = scratch.0.join("out.txt");
    let ran = Command::new("node")
        .arg(&driver)
        .arg(&plugin)
        .arg(&out_file)
        .env("ZENO_DAEMON", &fake_daemon)
        .env_remove("ZENO_PANE_TOKEN")
        .output()
        .unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let text = std::fs::read_to_string(&out_file).unwrap();
    assert!(text.starts_with("tool body\n\n"), "{text}");
    assert!(text.contains("printed before hang"), "{text}");
}

const OPENCODE_REAL_DAEMON_DRIVER: &str = r#"
import { writeFileSync } from "node:fs";
const { Zeno } = await import(process.argv[2]);
const outPath = process.argv[3];
const client = {
  config: { providers: async () => ({ data: { providers: [] } }) },
  session: { get: async () => ({}) },
};
const plugin = await Zeno({ client });
await plugin.event({
  event: { type: "session.created", properties: { sessionID: "ses_main", info: { id: "ses_main" } } },
});
await plugin.event({
  event: { type: "session.status", properties: { sessionID: "ses_main", status: { type: "busy" } } },
});
await plugin.event({
  event: {
    type: "session.created",
    properties: { sessionID: "ses_child", info: { id: "ses_child", parentID: "ses_main" } },
  },
});
const childOut = { title: "", metadata: {}, output: "child tool" };
await plugin["tool.execute.after"](
  { tool: "bash", sessionID: "ses_child", callID: "c1", args: {} },
  childOut,
);
const firstOut = { title: "", metadata: {}, output: "first tool" };
await plugin["tool.execute.after"](
  { tool: "bash", sessionID: "ses_main", callID: "c2", args: {} },
  firstOut,
);
const secondOut = { title: "", metadata: {}, output: "second tool" };
await plugin["tool.execute.after"](
  { tool: "bash", sessionID: "ses_main", callID: "c3", args: {} },
  secondOut,
);
writeFileSync(outPath, JSON.stringify({ child: childOut.output, first: firstOut.output, second: secondOut.output }));
"#;

fn run_opencode_real_daemon(daemon: &crate::support::Daemon) -> serde_json::Value {
    let scratch = Scratch::new("opencode-real-daemon");
    let plugin = scratch.0.join("zeno.mjs");
    std::fs::copy(OPENCODE_PLUGIN, &plugin).unwrap();
    let driver = scratch.0.join("driver.mjs");
    std::fs::write(&driver, OPENCODE_REAL_DAEMON_DRIVER).unwrap();
    let out_file = scratch.0.join("result.json");
    let ran = Command::new("node")
        .arg(&driver)
        .arg(&plugin)
        .arg(&out_file)
        .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .env("ZENO_PANE", "p1")
        .env_remove("ZENO_PANE_TOKEN")
        .output()
        .unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap()
}

/// Runs OpenCode's real `zeno.js` plugin (and real `execDaemon` subprocesses) against a real
/// `zeno-daemon` with a minted delegated token: `--now` messages land in `tool.execute.after`
/// and are counted read, `--when-idle` stays unread, and sub-agent tool calls leave `--now`
/// messages for the top-level session.
#[test]
fn opencodes_plugin_delivers_now_messages_from_a_real_daemon_and_keeps_when_idle_unread() {
    use proto::msg_request::{self, Request as Asked};
    use proto::request::Service;

    let daemon = crate::support::Daemon::start_detecting_as("opencode", &[]);
    let mut control = daemon.connect();
    crate::support::make(
        &mut control,
        crate::support::create("p1", crate::support::in_new_tab("t1")),
    );
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);

    let mut ask = |caller: msg_request::Caller, request: Asked| {
        let asked = control
            .ask(Service::Msg(proto::MsgRequest { caller: Some(caller), request: Some(request) }));
        assert_eq!(asked.answer.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
        asked.answer
    };
    let worker = msg_request::Caller { pane: Some("p1".to_string()), ..Default::default() };
    let lead = msg_request::Caller { as_name: Some("lead".to_string()), ..Default::default() };
    for group in ["urgent", "later"] {
        for caller in [worker.clone(), lead.clone()] {
            ask(
                caller,
                Asked::Join(msg_request::Join { name: None, group: Some(group.to_string()) }),
            );
        }
    }
    for (group, body, delivery) in [
        ("urgent", "urgent for tool call", proto::Delivery::Now),
        ("later", "save until idle", proto::Delivery::WhenIdle),
    ] {
        ask(
            lead.clone(),
            Asked::Post(msg_request::Post {
                group: Some(group.to_string()),
                body: body.to_string(),
                delivery: delivery.into(),
                ..Default::default()
            }),
        );
    }

    let results = run_opencode_real_daemon(&daemon);
    assert_eq!(results["child"], "child tool");
    let first = results["first"].as_str().unwrap();
    assert!(first.starts_with("first tool\n\n"), "{first}");
    assert!(first.contains("urgent for tool call"), "{first}");
    assert!(!first.contains("save until idle"), "{first}");
    assert_eq!(results["second"], "second tool");

    let who =
        ask(worker.clone(), Asked::Who(msg_request::Who { group: Some("later".to_string()) }));
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Members(members)),
        ..
    })) = who.detail
    else {
        panic!("expected members, got {who:?}");
    };
    let me = members.members.iter().find(|m| m.name == "p1").expect("p1 in later");
    assert_eq!(me.receives_at_work, Some(true), "expected hooked pane: {me:?}");
    assert_eq!(me.unread.len(), 1, "when-idle stays unread: {me:?}");

    let remaining = ask(
        worker,
        Asked::Read(msg_request::Read { group: Some("later".to_string()), ..Default::default() }),
    );
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Entries(entries)),
        ..
    })) = remaining.detail
    else {
        panic!("expected entries, got {remaining:?}");
    };
    let bodies: Vec<&str> = entries
        .groups
        .iter()
        .flat_map(|g| &g.entries)
        .filter_map(|e| match &e.what {
            Some(proto::msg_answer::entry::What::Post(p)) => Some(p.body.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies, ["save until idle"]);
}

/// A tool call's report counts the messages it read as read only once it has printed them for
/// its hook: one whose output goes nowhere leaves them unread, and the next report hands them
/// over and counts them read.
#[test]
fn a_hooks_read_counts_messages_read_only_once_it_printed_them() {
    use proto::msg_request::{self, Request as Asked};
    use proto::request::Service;

    let daemon = crate::support::Daemon::start_detecting();
    let mut control = daemon.connect();
    crate::support::make(
        &mut control,
        crate::support::create("p1", crate::support::in_new_tab("t1")),
    );
    daemon.run_agent("p1");
    let mut ask = |caller: msg_request::Caller, request: Asked| {
        let asked = control
            .ask(Service::Msg(proto::MsgRequest { caller: Some(caller), request: Some(request) }));
        assert_eq!(asked.answer.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    };
    let worker = msg_request::Caller { pane: Some("p1".to_string()), ..Default::default() };
    let lead = msg_request::Caller { as_name: Some("lead".to_string()), ..Default::default() };
    for caller in [worker, lead.clone()] {
        let join = msg_request::Join { name: None, group: Some("crew".to_string()) };
        ask(caller, Asked::Join(join));
    }
    let post = msg_request::Post {
        group: Some("crew".to_string()),
        body: "take the lexer".to_string(),
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    };
    ask(lead.clone(), Asked::Post(post.clone()));

    let report_as = |stdout: Stdio, more: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zeno-daemon"))
            .args(["report", "--agent", "claude", "--state", "working", "--read-messages"])
            .arg("at-work")
            .args(more)
            .env_clear()
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .env("ZENO_PANE", "p1")
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    };
    let report = |stdout: Stdio| report_as(stdout, &[]);
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let unprinted = report(Stdio::from(writer));
    let said = String::from_utf8_lossy(&unprinted.stderr);
    assert!(unprinted.status.success(), "{said}");
    assert!(said.contains("could not be printed"), "{said}");

    let handed = report(Stdio::piped());
    let printed = String::from_utf8_lossy(&handed.stdout);
    assert!(
        printed.contains("take the lexer"),
        "{printed}{}",
        String::from_utf8_lossy(&handed.stderr)
    );
    let again = report(Stdio::piped());
    assert_eq!(String::from_utf8_lossy(&again.stdout), "", "printed messages count as read");

    // Printed as the hook's JSON by the report itself, so no `jq` stands between it and Codex.
    ask(lead, Asked::Post(msg_request::Post { body: "then the parser".to_string(), ..post }));
    let as_context = report_as(Stdio::piped(), &["--print-as", "context:PostToolUse"]);
    let printed: serde_json::Value = serde_json::from_slice(&as_context.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&as_context.stdout)));
    assert_eq!(printed["hookSpecificOutput"]["hookEventName"], "PostToolUse", "{printed}");
    let context = printed["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or_default();
    assert!(context.contains("then the parser"), "{printed}");
    let after = report_as(Stdio::piped(), &["--print-as", "context:PostToolUse"]);
    assert_eq!(String::from_utf8_lossy(&after.stdout), "", "printed as JSON, they count as read");
}

/// The calls a run of [`a_tool_calls_report_and_read_within_budget`] averages over.
const TOOL_CALLS: u32 = 50;

/// What a tool call's hook costs the agent: `report` run as Claude Code's PostToolUse hook runs
/// it, spawned and waited on. Every session in a pane pays it at every tool call, in a group or
/// not, so it is budgeted per call: the report alone as the hook ran it before it read messages,
/// and with the read, for a session in no group and for an agent in one with nothing unread. The
/// best of five runs, so that a moment's load on a shared machine does not decide it.
#[test]
#[ignore = "./dev --perf checks the wall-clock budget on a quiet machine"]
fn a_tool_calls_report_and_read_within_budget() {
    use proto::msg_request::{self, Request as Asked};
    use proto::request::Service;

    let daemon = crate::support::Daemon::start_detecting();
    let mut control = daemon.connect();
    crate::support::make(
        &mut control,
        crate::support::create("p1", crate::support::in_new_tab("t1")),
    );
    daemon.run_agent("p1");
    let input = r#"{"session_id":"s1","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
    let report = ["report", "--unless", "/agent_id", "--agent", "claude", "--state", "working"];
    let calls = |reading: bool| {
        (0..5)
            .map(|_| {
                let started = std::time::Instant::now();
                for _ in 0..TOOL_CALLS {
                    let mut call = Command::new(env!("CARGO_BIN_EXE_zeno-daemon"));
                    call.args(report)
                        .env_clear()
                        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
                        .env("ZENO_PANE", "p1")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped());
                    if reading {
                        call.args(["--read-messages", "at-work"]);
                    }
                    let mut call = call.spawn().unwrap();
                    call.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
                    let ran = call.wait_with_output().unwrap();
                    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
                }
                started.elapsed() / TOOL_CALLS
            })
            .min()
            .unwrap()
    };

    let alone = calls(false);
    let in_no_group = calls(true);
    let join = Asked::Join(msg_request::Join {
        name: Some("worker".to_string()),
        group: Some("integrator+worker".to_string()),
    });
    let caller = msg_request::Caller { pane: Some("p1".to_string()), ..Default::default() };
    let joined =
        control.ask(Service::Msg(proto::MsgRequest { caller: Some(caller), request: Some(join) }));
    assert_eq!(joined.answer.outcome(), proto::Outcome::Done, "{}", joined.answer.reason);
    let in_a_group = calls(true);
    println!(
        "A tool call's hook: report alone {alone:?}, with the read in no group {in_no_group:?}, \
         in a group with nothing unread {in_a_group:?} (best of 5 runs of {TOOL_CALLS} calls)"
    );
    for (case, took) in [("in no group", in_no_group), ("in a group", in_a_group)] {
        assert!(
            took <= alone + TOOL_CALL_READ_BUDGET,
            "a tool call's report and read {case} took {took:?}, more than the report alone \
             ({alone:?}) and {TOOL_CALL_READ_BUDGET:?}.\n  Every session in a pane pays this at \
             every tool call.\n  Check what the daemon's read for a hook does before it finds \
             nothing to read, and whether `report` waits on anything new."
        );
    }
    assert!(
        alone <= TOOL_CALL_BUDGET,
        "a tool call's report took {alone:?}, past {TOOL_CALL_BUDGET:?}.\n  Every session in \
         a pane pays this at every tool call.\n  Check what `report` does before it dials, and \
         what the daemon does with a report."
    );
}

/// What a tool call's report may cost, spawned and answered: 3.0 ms was measured on an M2 Pro
/// at a load of 16, so this is five times that.
const TOOL_CALL_BUDGET: Duration = Duration::from_millis(15);

/// What reading messages may add to a tool call's report: 0.15 ms was measured beside the 3.0
/// ms above, in a group with nothing unread and in none.
const TOOL_CALL_READ_BUDGET: Duration = Duration::from_millis(2);
