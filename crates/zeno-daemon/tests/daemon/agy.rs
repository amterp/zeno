use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::api_panes::current_pane;
use crate::attention::msg;
use crate::harness_hooks::legacy_report;
use crate::persistence::{directory, record, until_saved};
use crate::resume::restarted;
use crate::support::*;
use proto::AgentState::{Blocked, Idle, Working};
use proto::msg_request::{self, Request as Asked};
use serde_json::Value;

const PLUGIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/agy/plugin");
const HOOKS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../extras/harnesses/agy/plugin/hooks.json"
));
const REPORTS: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/agy-1.5.14/reports.jsonl"));
const COMPACT_REPORTS: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/agy-1.6.4/reports.jsonl"));
const TOKEN_STATUS: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/agy-1.5.31/statusline.json"));
const AGY_PEER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/daemon/agy-peer.sh");

#[test]
fn compact_queues_its_follow_up_while_antigravity_is_compacting() {
    check_compaction_follow_up("carry-on queued");
}

#[test]
fn compact_recognizes_antigravity_auto_submitting_its_queued_follow_up() {
    check_compaction_follow_up("carry-on immediate");
}

fn check_compaction_follow_up(prompt: &str) {
    let mut bench = AntigravityPane::start();
    let answer = bench.control.ask(pane(proto::pane_request::Request::Compact(
        proto::pane_request::Compact {
            pane: "p1".into(),
            focus: Some("keep the plan and tests".into()),
            then: Some(prompt.into()),
            guards: None,
        },
    )));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.answer.reason);
    let queued = bench.work.join("queued-prompts");
    until(
        "the follow-up to be queued during compaction",
        || queued.metadata().is_ok_and(|file| file.len() != 0),
        || screen_text(&mut bench.control, "p1"),
    );
    assert_eq!(written(&bench.work.join("compact")), "/compact keep the plan and tests\n");
    let expected = format!("compacting\t{prompt}\n");
    assert_eq!(written(&queued), expected);
    until_some("Zeno to observe the follow-up leave the composer", || {
        bench.pane().pending.is_empty().then_some(())
    });
    bench.command("frame {number} idle");
    bench.until_state(Idle);
    assert_eq!(written(&queued), expected);
}

struct AntigravityPane {
    daemon: Daemon,
    control: Control,
    work: PathBuf,
    sequence: usize,
}

impl AntigravityPane {
    /// A pane whose hooks add nothing at a conversation's start, so that a test of what they
    /// report can expect `{}` from them.
    fn start() -> Self {
        Self::start_with_session_start(false)
    }

    fn start_with_session_start(session_start: bool) -> Self {
        let daemon = daemon();
        let mut control = daemon.connect();
        let work = directory(&daemon, "scratch cwd");
        let home = daemon.root().join("home");
        let bin = home.join(".zeno/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agent = bin.join("agy");
        std::os::unix::fs::symlink(AGY_PEER, &agent).unwrap();
        std::fs::write(work.join("plugin"), PLUGIN).unwrap();
        let opt_out = if session_start { "" } else { "export ZENO_SESSION_START=off\n" };
        std::fs::write(
            home.join(".profile"),
            format!("PATH=\"$HOME/.zeno/bin:$PATH\"\nexport PATH\nPS1='$ '\n{opt_out}"),
        )
        .unwrap();
        let create = proto::pane_request::Create {
            directory: Some(work.display().to_string()),
            ..create("p1", in_new_tab("t1"))
        };
        make(&mut control, create);
        let mut pane = Self { daemon, control, work, sequence: 0 };
        pane.launch();
        pane
    }

    fn launch(&mut self) {
        until_text(&mut self.control, "p1", "$");
        self.daemon.type_into("p1", "agy");
        until_text(&mut self.control, "p1", "AGY-READY");
        self.until_state(Idle);
    }

    fn send(&mut self, action: &str, payload: &Value) -> String {
        let mut payload = payload.clone();
        if payload["cwd"] == "/tmp/capture" {
            payload["cwd"] = self.work.to_str().unwrap().into();
        }
        if let Some(path) = payload["transcriptPath"].as_str()
            && let Some(relative) = path.strip_prefix("/tmp/capture/")
        {
            payload["transcriptPath"] = self.work.join(relative).display().to_string().into();
        }
        let input = format!("{payload}\n\n");
        std::fs::write(self.work.join("input"), &input).unwrap();
        self.command(action);
        input
    }

    fn command(&mut self, action: &str) {
        self.sequence += 1;
        self.daemon.type_into("p1", &action.replace("{number}", &self.sequence.to_string()));
        until_text(&mut self.control, "p1", &format!("AGY-DONE {}", self.sequence));
    }

    fn hook(&mut self, payload: &Value, conversation: &str) {
        self.hook_as("hook", payload, conversation);
    }

    fn hook_as(&mut self, action: &str, payload: &Value, conversation: &str) {
        assert_eq!(self.hook_output_as(action, payload, conversation), serde_json::json!({}));
    }

    fn hook_output(&mut self, payload: &Value, conversation: &str) -> Value {
        self.hook_output_as("hook", payload, conversation)
    }

    fn hook_output_as(&mut self, action: &str, payload: &Value, conversation: &str) -> Value {
        let hooks: Value = serde_json::from_str(HOOKS).unwrap();
        let event = payload["hookEventName"].as_str().unwrap();
        let command = hooks["zeno"][event][0]["command"].as_str().unwrap();
        self.send(&format!("{action} {{number}} {conversation} {command}"), payload);
        let raw = written(&self.work.join("hook-output"));
        serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("invalid hook JSON ({error}): {raw}"))
    }

    fn status(&mut self, payload: &Value) {
        let input = self.send("status {number}", payload);
        assert_eq!(written(&self.work.join("drawn")), input);
        assert_eq!(written(&self.work.join("draw-exit")), "7\n");
    }

    fn pane(&mut self) -> proto::Pane {
        record(&snapshot(&mut self.control), "p1").clone()
    }

    fn transcript(&self) -> Option<api::SessionTranscript> {
        current_pane(&self.daemon, "p1").session_transcript
    }

    fn until_state(&mut self, expected: proto::AgentState) {
        until(
            &format!("agy to be {expected:?}"),
            || {
                let pane = self.pane();
                pane.harness.as_deref() == Some("agy") && pane.agent_state() == expected
            },
            (),
        );
    }
}

fn payload(name: &str) -> Value {
    recorded(REPORTS, name)
}

fn recorded(reports: &str, name: &str) -> Value {
    reports
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no recording for {name}"))["payload"]
        .clone()
}

fn conversation(payload: &Value) -> &str {
    payload["conversationId"].as_str().unwrap()
}

#[test]
fn antigravity_helper_gets_its_first_prompt_after_trust_and_rename() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let work = directory(&daemon, "trust startup");
    std::fs::write(work.join("plugin"), PLUGIN).unwrap();
    let agy = daemon.root().join("home/.zeno/bin/agy");
    std::os::unix::fs::symlink(AGY_PEER, &agy).unwrap();
    make(&mut control, create("p2", in_new_tab("t2")));
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!("'{}' startup-prompt-test", agy.display())),
            directory: Some(work.display().to_string()),
            name: Some("builder".to_string()),
            prompt: Some("brief about the parser".to_string()),
            ..helper("p1", "p2", among_helpers("t1", "helpers"))
        },
    );
    until_text(&mut control, "p1", "Yes, I trust this folder");
    until(
        "Antigravity to be found",
        || record(&snapshot(&mut control), "p1").harness.as_deref() == Some("agy"),
        (),
    );
    daemon.advance(Duration::from_secs(3));
    daemon.advance(Duration::from_secs(1));
    let mut agent = AntigravityPane { daemon, control, work, sequence: 0 };
    agent.until_state(Blocked);
    assert!(!agent.work.join("briefs").exists());
    agent.daemon.type_into("p1", "");
    until_text(&mut agent.control, "p1", "AGY-READY");
    agent.daemon.advance(Duration::from_secs(1));
    agent.until_state(Idle);

    agent.daemon.advance(Duration::from_secs(3));
    until("Antigravity to read the rename", || agent.work.join("rename-started").exists(), ());
    agent.daemon.advance(Duration::from_secs(1));
    agent.daemon.advance(Duration::from_secs(2));
    std::fs::write(agent.work.join("rename-release"), "").unwrap();

    until_text(&mut agent.control, "p1", "AGY-RENAMED");
    agent.daemon.advance(Duration::from_secs(1));
    let briefs = agent.work.join("briefs");
    until("Antigravity to read the first prompt", || briefs.exists(), ());
    assert_eq!(written(&briefs), "brief about the parser\n");
}

#[test]
fn recorded_antigravity_hooks_and_status_reach_the_panes_daemon() {
    let mut agent = AntigravityPane::start();
    agent.status(&payload("authenticating"));
    assert!(agent.pane().facts.is_none());
    agent.send("status-sample {number}", &payload("startup"));
    assert_eq!(agent.pane().session, None);

    let start = payload("start");
    let first = conversation(&start);
    agent.hook(&start, "an-unrelated-conversation");
    assert_eq!(agent.pane().session, None);
    agent.hook(&start, first);
    let pane = agent.pane();
    assert_eq!(pane.session.as_deref(), Some(first));
    let resume = pane.resume.unwrap().command;
    assert_eq!(&resume[1..], ["--conversation", first]);
    assert_eq!(PathBuf::from(&resume[0]).file_name().unwrap(), "agy");
    let transcript = agent.transcript().expect("the hook reported the transcript");
    assert_eq!(transcript.session_id, first);
    assert_eq!(transcript.directory, agent.work.display().to_string());
    assert_eq!(transcript.path, agent.work.join("first-full.jsonl").display().to_string());
    assert!(agent.pane().context_change.is_none());

    agent.hook(&payload("pre-invocation"), first);
    agent.until_state(Working);

    let mut continuing = payload("stop");
    continuing["continuationActive"] = true.into();
    agent.hook(&continuing, first);
    assert_eq!(agent.pane().agent_state(), Working);

    agent.status(&payload("approval"));
    agent.until_state(Blocked);
    agent.hook(&payload("stop"), first);
    agent.until_state(Idle);

    let mut late_status = payload("approval");
    late_status["tool_confirmation_pending"] = false.into();
    late_status["context_window"]["used_percentage"] = 4.into();
    agent.send("status-sample {number}", &late_status);
    let report = written(&agent.work.join("last-report"));
    assert!(report.contains("--context-used 4"), "the status facts landed: {report}");
    assert!(!report.contains("--state"), "a late status must respect Stop: {report}");

    let renamed = payload("renamed");
    agent.status(&renamed);
    until(
        "the adapter's current title",
        || agent.pane().name.as_deref() == Some("Zeno Capture"),
        (),
    );
    let facts = agent.pane().facts.unwrap();
    assert_eq!(facts.model.as_deref(), Some("Gemini 3.8 Flash (Low)"));
    assert_eq!(facts.effort.as_deref(), Some("low"));
    assert!(facts.context_used.is_some_and(|used| used > 0.0));
    assert_eq!(facts.cost_usd, None);

    let mut second = payload("second-start");
    second.as_object_mut().unwrap().remove("transcriptPath");
    agent.hook(&second, conversation(&second));
    agent.send("status-sample {number}", &renamed);
    let pane = agent.pane();
    assert_eq!(pane.session.as_deref(), Some(conversation(&second)));
    assert_eq!(pane.facts.and_then(|facts| facts.context_used), None);
    let change = pane.context_change.expect("a new session in the same launch clears context");
    assert_eq!(change.kind(), proto::ContextChangeKind::Cleared);
    assert!(agent.transcript().is_none());
    agent.hook(&payload("second-start"), conversation(&second));
    assert_eq!(agent.pane().context_change, Some(change));
    let replaced = agent.transcript().expect("the next valid path replaces the missing one");
    assert_eq!(replaced.session_id, conversation(&second));
    assert_eq!(replaced.path, agent.work.join("second-full.jsonl").display().to_string());
}

/// Antigravity adds a SessionStart hook's `injectSteps` to the conversation, so `report.py` wraps
/// what `zeno-daemon session-start` prints there, for the pane's own conversation only.
#[test]
fn antigravity_is_told_about_zeno_as_its_own_conversation_starts() {
    let mut agent = AntigravityPane::start_with_session_start(true);
    let start = payload("start");
    let first = conversation(&start);
    let told = |output: &Value| {
        output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .is_some_and(|text| text.starts_with("# Zeno\n") && text.contains(", id `p1`"))
    };
    // A nested agy's hook carries this pane's environment; the daemon refuses its report.
    assert!(!told(&agent.hook_output_as("nested", &start, first)));
    let output = agent.hook_output(&start, first);
    assert!(told(&output), "{output}");
    assert!(!told(&agent.hook_output(&start, first)), "told twice about one conversation");

    let mut subagent = start.clone();
    subagent["rootConversationId"] = "another-conversation".into();
    assert!(!told(&agent.hook_output(&subagent, first)));
    assert!(!told(&agent.hook_output(&start, "an-unrelated-conversation")));
    let output = agent.hook_output(&payload("pre-invocation"), first);
    assert!(!told(&output), "{output}");
}

#[test]
fn antigravity_provenance_requires_the_foreground_hook_and_the_live_directory() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let first = conversation(&start);
    let mut detached = start.clone();
    detached["cwd"] = agent.work.display().to_string().into();
    std::fs::write(agent.work.join("detached-input"), detached.to_string()).unwrap();
    let output = Command::new("python3")
        .args([
            "-c",
            // With no PATH, Linux's python3 leaves sys.executable empty.
            "import os, sys; exe = sys.executable or os.path.realpath('/proc/self/exe'); \
             os.setsid(); os.execv(exe, [exe, *sys.argv[1:]])",
        ])
        .arg(format!("{PLUGIN}/report.py"))
        .arg("hook")
        .env_clear()
        .env("ANTIGRAVITY_CONVERSATION_ID", first)
        .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
        .env("ZENO_DAEMON_SOCKET", agent.daemon.socket_path())
        .env("ZENO_PANE", "p1")
        .env("TMPDIR", &agent.work)
        .stdin(Stdio::from(std::fs::File::open(agent.work.join("detached-input")).unwrap()))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"{}\n");
    assert!(agent.pane().session.is_none());

    agent.hook_as("nested", &start, first);
    assert!(agent.pane().session.is_none());
    assert!(agent.transcript().is_none());

    let mut invalid = start.clone();
    invalid["transcriptPath"] = "relative.jsonl".into();
    agent.hook(&invalid, first);
    assert_eq!(agent.pane().session.as_deref(), Some(first));
    assert!(agent.transcript().is_none());

    let mut status = payload("renamed");
    status["transcript_path"] = "/desktop/wrong.jsonl".into();
    agent.send("status-sample {number}", &status);
    assert!(agent.transcript().is_none());

    let mut other_directory = start;
    other_directory["cwd"] = directory(&agent.daemon, "different cwd").display().to_string().into();
    let first = conversation(&other_directory);
    agent.hook(&other_directory, first);
    assert!(agent.transcript().is_none());

    let pre = payload("pre-invocation");
    agent.hook(&pre, conversation(&pre));
    assert_eq!(agent.transcript().unwrap().session_id, conversation(&pre));
}

#[test]
fn antigravity_resumes_a_saved_id_and_reports_fresh_provenance() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let first = conversation(&start);
    agent.hook(&start, first);
    let before = agent.transcript().expect("initial transcript");
    until_saved(&agent.daemon, first);

    agent.control = restarted(&mut agent.daemon, &mut agent.control);
    until_text(&mut agent.control, "p1", "AGY-READY");
    agent.until_state(Idle);
    assert_eq!(written(&agent.work.join("argv")), format!("--conversation\n{first}\n"));
    assert_eq!(agent.pane().session.as_deref(), Some(first));
    assert!(agent.transcript().is_none());

    agent.hook(&payload("pre-invocation"), first);
    assert_eq!(agent.transcript(), Some(before));
    assert!(agent.pane().context_change.is_none());
}

#[test]
fn antigravity_drops_the_previous_launch_and_ignores_a_stale_invocation() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    agent.hook(&start, conversation(&start));
    agent.daemon.type_into("p1", "quit");
    until("the old agent to leave", || agent.pane().harness.is_none(), ());
    agent.launch();

    let mut next = payload("second-start");
    next["hookEventName"] = "PreInvocation".into();
    let second = conversation(&next);
    agent.hook(&next, second);
    assert_eq!(agent.transcript().unwrap().session_id, second);
    assert!(agent.pane().context_change.is_none());

    let stale = payload("pre-invocation");
    agent.hook(&stale, conversation(&stale));
    assert_eq!(agent.transcript().unwrap().session_id, second);
}

#[test]
fn antigravity_retries_a_clear_after_the_start_report_times_out() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let first = conversation(&start);
    agent.hook(&start, first);

    let mut next = payload("second-start");
    std::fs::write(agent.work.join("hold-report"), "hold once\n").unwrap();
    agent.hook(&next, conversation(&next));
    assert!(agent.work.join("held-report").exists());
    assert_eq!(agent.transcript().unwrap().session_id, first);
    assert!(agent.pane().context_change.is_none());

    next["hookEventName"] = "PreInvocation".into();
    let second = conversation(&next);
    agent.hook(&next, second);
    assert_eq!(agent.transcript().unwrap().session_id, second);
    let change = agent.pane().context_change.expect("retry reports the clear");
    assert_eq!(change.kind(), proto::ContextChangeKind::Cleared);

    agent.hook(&payload("pre-invocation"), first);
    assert_eq!(agent.transcript().unwrap().session_id, second);
    assert_eq!(agent.pane().context_change, Some(change));
}

#[test]
fn antigravity_keeps_session_identity_when_protocol_1_18_omits_provenance() {
    let mut agent = AntigravityPane::start();
    let socket = agent.daemon.root().join("old-report.sock");
    std::fs::write(agent.work.join("old-socket"), socket.display().to_string()).unwrap();
    let receiver = legacy_report(&socket);
    let start = payload("start");
    agent.hook_as("old-hook", &start, conversation(&start));
    assert!(written(&agent.work.join("last-report")).contains("--session-transcript"));
    let report = receiver.join().unwrap();
    assert_eq!(report.session.as_deref(), Some(conversation(&start)));
    assert!(report.session_transcript.is_none());
}

/// What Antigravity 1.5.27 adds to a conversation's transcript once it has compacted it.
fn checkpoint(step: u32) -> String {
    serde_json::json!({
        "step_index": step, "source": "SYSTEM", "type": "CHECKPOINT", "status": "DONE",
        "content": "# Resuming from a compaction\n\nYou are continuing work",
    })
    .to_string()
        + "\n"
}

/// agy's status line can give the tokens its context holds and its model's whole window. The
/// adapter sends those rather than agy's own percent, so the pane's percent is of the whole
/// window, as every harness's is.
#[test]
fn antigravity_reports_its_context_in_tokens_when_its_status_line_gives_them() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    agent.hook(&start, conversation(&start));
    let mut counted = payload("renamed");
    counted["context_window"] = serde_json::json!({
        "used_percentage": 40,
        "context_window_size": 1_000_000,
        "current_usage": {
            "input_tokens": 1000,
            "cache_creation_input_tokens": 9000,
            "cache_read_input_tokens": 240_000,
            "output_tokens": 50
        }
    });
    agent.send("status-sample {number}", &counted);
    let report = written(&agent.work.join("last-report"));
    assert!(
        report.contains("--context-tokens 250000 --context-window-tokens 1000000"),
        "the counts were sent: {report}"
    );
    assert!(!report.contains("--context-used"), "agy's own percent was sent: {report}");
    until(
        "the percent of the whole window",
        || {
            let facts = agent.pane().facts.unwrap_or_default();
            (facts.context_used, facts.context_window_tokens) == (Some(25.0), Some(1_000_000))
        },
        (),
    );
}

#[test]
fn antigravity_reports_full_window_usage_from_a_recorded_status_line() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    agent.hook(&start, conversation(&start));
    agent.status(&serde_json::from_str(TOKEN_STATUS).unwrap());

    let facts = until_some("the recorded Antigravity context report", || {
        let facts = agent.pane().facts.unwrap_or_default();
        facts.context_used.is_some().then_some(facts)
    });
    assert_eq!(facts.context_tokens, Some(29_558));
    assert_eq!(facts.context_window_tokens, Some(1_048_576));
    assert_eq!(facts.context_used, Some(2.818_870_5));
}

fn compact_stop() -> Value {
    let mut stop = payload("stop");
    stop["terminationReason"] = "TERMINAL_CUSTOM_HOOK".into();
    stop["lastUserInput"] = "/compact".into();
    stop
}

#[test]
fn antigravity_reports_the_compaction_its_transcript_records_once() {
    let mut agent = AntigravityPane::start();
    let transcript = agent.work.join("first-full.jsonl");
    // One from before this launch, as a resumed conversation holds.
    std::fs::write(&transcript, checkpoint(3)).unwrap();
    let start = payload("start");
    let conversation = conversation(&start);
    let full = payload("renamed");
    agent.hook(&start, conversation);
    agent.hook(&payload("pre-invocation"), conversation);
    agent.hook(&compact_stop(), conversation);
    agent.until_state(Idle);
    agent.send("status-sample {number}", &full);
    let before = agent.pane();
    assert!(before.context_change.is_none(), "a stop with nothing new recorded");
    assert!(before.facts.unwrap().context_used.is_some());

    agent.hook(&payload("pre-invocation"), conversation);
    std::fs::write(&transcript, checkpoint(3) + &checkpoint(10)).unwrap();
    agent.hook(&compact_stop(), conversation);
    agent.until_state(Idle);
    let after = agent.pane();
    let change = after.context_change.expect("the compaction");
    assert_eq!(change.kind(), proto::ContextChangeKind::Compacted);
    assert_eq!(after.context_generation, before.context_generation + 1);
    assert_eq!(after.facts.and_then(|facts| facts.context_used), None);

    agent.hook(&payload("pre-invocation"), conversation);
    agent.send("status-sample {number}", &full);
    assert_eq!(agent.pane().facts.and_then(|facts| facts.context_used), None, "the old size");
    agent.hook(&payload("stop"), conversation);
    let mut smaller = full;
    smaller["context_window"]["used_percentage"] = 2.into();
    agent.send("status-sample {number}", &smaller);
    let pane = agent.pane();
    assert_eq!(pane.facts.and_then(|facts| facts.context_used), Some(2.0));
    assert_eq!(pane.context_change, Some(change), "reported once");
    assert_eq!(pane.context_generation, after.context_generation);
}

#[test]
fn antigravity_reports_a_compaction_while_its_background_tasks_run() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let conversation = conversation(&start);
    agent.hook(&start, conversation);
    agent.hook(&payload("pre-invocation"), conversation);
    agent.until_state(Working);
    std::fs::write(agent.work.join("first-full.jsonl"), checkpoint(10)).unwrap();
    let mut stop = compact_stop();
    stop["fullyIdle"] = false.into();
    agent.hook(&stop, conversation);
    let pane = agent.pane();
    assert_eq!(pane.agent_state(), Working);
    let change = pane.context_change.expect("the compaction");
    assert_eq!(change.kind(), proto::ContextChangeKind::Compacted);
}

#[test]
fn antigravity_wakes_an_empty_composer_and_holds_drafts_dialogs_and_working_turns() {
    let mut agent = AntigravityPane::start();
    let mut client = agent.daemon.api();
    let wakes = agent.work.join("wakes");
    let recipient = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    assert!(agent.pane().session.is_none(), "the first brief precedes the first session");

    for (index, frame) in ["idle", "draft", "dialog", "working"].into_iter().enumerate() {
        if frame != "idle" {
            agent.command(&format!("frame {{number}} {frame}"));
            match frame {
                "dialog" => agent.until_state(Blocked),
                "working" => agent.until_state(Working),
                _ => {}
            }
        }
        let body = format!("brief while {frame}");
        let asked = client.ask(post(api::NewPost {
            operation: frame.into(),
            to: vec!["p1".into()],
            body: body.clone(),
            // What reaches it once idle is held by each frame; one to reach it at once is typed
            // into a working turn.
            delivery: proto::Delivery::WhenIdle.into(),
            ..Default::default()
        }));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
        let posted = asked.posted();
        if frame != "idle" {
            let outcome = &posted.recipient_outcomes[0];
            assert_eq!(outcome.disposition(), api::PostDisposition::Deferred, "{outcome:?}");
            assert!(outcome.reason.is_some());
            if frame == "draft" {
                until(
                    "the doorbell to see the draft",
                    || agent.pane().wake_held.is_some_and(|reason| reason.contains("not sent")),
                    (),
                );
            } else {
                let reason = if frame == "dialog" {
                    "it is at a dialog, waiting for somebody to answer it"
                } else {
                    "waiting for the agent to go idle"
                };
                assert_eq!(outcome.reason.as_deref(), Some(reason));
                // Activity deferrals do not set wake_held. Leave the frame up past the
                // doorbell's three-second quiet period so a stray ring can reach the peer.
                std::thread::sleep(Duration::from_secs(4));
            }
            assert_eq!(written(&wakes).lines().count(), index, "wake reached {frame}");
            agent.command("frame {number} idle");
            agent.until_state(Idle);
        }
        let heard = until_some("a typed wake", || {
            let text = std::fs::read_to_string(&wakes).ok()?;
            (text.lines().count() > index).then_some(text)
        });
        let (received_at, notice) = heard.lines().nth(index).unwrap().split_once('\t').unwrap();
        assert_eq!(received_at, "idle", "{notice}");
        assert!(notice.starts_with(&format!("[zeno] {}", posted.group)), "{notice}");
        assert!(notice.contains(&format!("zeno msg read --group {}", posted.group)), "{notice}");

        let read = Asked::Read(msg_request::Read {
            group: Some(posted.group.clone()),
            ..Default::default()
        });
        let read = expect(&mut agent.control, msg(&recipient, read), proto::Outcome::Done);
        let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
            answer: Some(proto::msg_answer::Answer::Entries(entries)),
            ..
        })) = read.answer.detail
        else {
            panic!("the wake's read got no entries: {:?}", read.answer);
        };
        assert!(entries.groups.iter().flat_map(|group| &group.entries).any(|entry| {
            matches!(&entry.what, Some(proto::msg_answer::entry::What::Post(post)) if post.body == body)
        }));
    }
}

#[test]
fn antigravity_waiting_on_its_background_tasks_has_not_finished() {
    let mut agent = AntigravityPane::start();
    agent.command("frame {number} working");
    agent.until_state(Working);
    agent.command("frame {number} tasks");
    agent.until_state(Idle);
    let pane = agent.pane();
    assert_eq!(pane.shown_state(), proto::PaneState::Waiting);
    assert!(!pane.finished_unseen);
    assert!(current_pane(&agent.daemon, "p1").rest.is_none());

    agent.command("frame {number} idle");
    until("the turn to finish", || agent.pane().shown_state() == proto::PaneState::Done, ());
}

/// The survey can stay drawn below the spinner of a turn that starts after it: the agent is at
/// work all the same, and blocked by the survey again once that turn ends.
#[test]
fn antigravity_at_work_under_its_feedback_survey_reads_working() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let conversation = conversation(&start);
    agent.hook(&start, conversation);
    agent.hook(&payload("pre-invocation"), conversation);
    agent.until_state(Working);
    agent.command("frame {number} survey");
    agent.hook(&payload("stop"), conversation);
    agent.until_state(Blocked);

    agent.command("frame {number} survey_working");
    agent.hook(&payload("pre-invocation"), conversation);
    agent.until_state(Working);
    assert_eq!(agent.pane().prompt_covered_by, None);

    agent.command("frame {number} survey");
    agent.hook(&payload("stop"), conversation);
    agent.until_state(Blocked);
    assert_eq!(agent.pane().prompt_covered_by.as_deref(), Some("a feedback survey"));
}

#[test]
fn antigravity_is_blocked_at_its_feedback_survey_though_its_hook_says_idle() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let conversation = conversation(&start);
    agent.hook(&start, conversation);
    agent.hook(&payload("pre-invocation"), conversation);
    agent.until_state(Working);
    agent.command("frame {number} survey");
    agent.hook(&payload("stop"), conversation);
    agent.until_state(Blocked);
    assert_eq!(agent.pane().prompt_covered_by.as_deref(), Some("a feedback survey"));

    let why = "a feedback survey covers its prompt, waiting for somebody to answer it";
    let asked = agent.daemon.api().ask(post(api::NewPost {
        operation: "survey".into(),
        to: vec!["p1".into()],
        body: "a brief".into(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    }));
    assert_eq!(asked.posted().recipient_outcomes[0].reason.as_deref(), Some(why));
    let who = Asked::Who(msg_request::Who::default());
    let caller = msg_request::Caller { as_name: Some("human".into()), ..Default::default() };
    let who = expect(&mut agent.control, msg(&caller, who), proto::Outcome::Done);
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Members(members)),
        ..
    })) = who.answer.detail
    else {
        panic!("expected members, got {:?}", who.answer);
    };
    let unread: Vec<_> = members.members.iter().flat_map(|member| &member.unread).collect();
    assert!(unread.iter().any(|unread| unread.why == why), "{unread:?}");

    agent.command("frame {number} idle");
    agent.until_state(Idle);
}

#[test]
fn antigravity_ignores_subagent_hooks_carrying_a_different_root_conversation() {
    let mut agent = AntigravityPane::start();
    let mut start = payload("start");
    let root = conversation(&start).to_string();
    start["rootConversationId"] = root.clone().into();
    agent.hook(&start, &root);

    let mut pre = payload("pre-invocation");
    pre["rootConversationId"] = root.clone().into();
    agent.hook(&pre, &root);
    agent.until_state(Working);
    let before_transcript = agent.transcript().expect("root transcript");

    // A sub-agent receives its own conversationId in both the payload and
    // ANTIGRAVITY_CONVERSATION_ID, while rootConversationId stays the parent's.
    let subagent = "00000000-0000-4000-8000-000000000099";
    let mut sub_start = payload("second-start");
    sub_start["conversationId"] = subagent.into();
    sub_start["rootConversationId"] = root.clone().into();
    agent.hook(&sub_start, subagent);

    let mut sub_pre = payload("pre-invocation");
    sub_pre["conversationId"] = subagent.into();
    sub_pre["rootConversationId"] = root.clone().into();
    agent.hook(&sub_pre, subagent);

    let mut sub_stop = payload("stop");
    sub_stop["conversationId"] = subagent.into();
    sub_stop["rootConversationId"] = root.clone().into();
    agent.hook(&sub_stop, subagent);

    let pane = agent.pane();
    assert_eq!(pane.session.as_deref(), Some(root.as_str()));
    assert_eq!(pane.agent_state(), Working);
    assert!(pane.context_change.is_none());
    assert_eq!(agent.transcript(), Some(before_transcript));
}

fn injected_system_message(output: &Value) -> &str {
    output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or_else(|| panic!("expected injectSteps systemMessage, got {output}"))
}

#[test]
fn antigravity_pre_invocation_hands_over_now_messages_and_leaves_when_idle_unread() {
    let mut agent = AntigravityPane::start();
    let mut client = agent.daemon.api();
    let start = payload("start");
    let root = conversation(&start).to_string();
    agent.hook(&start, &root);
    agent.command("frame {number} working");
    agent.until_state(Working);

    let pre = payload("pre-invocation");
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));

    let now_post = client.ask(post(api::NewPost {
        operation: "now-1".into(),
        to: vec!["p1".into()],
        body: "take the parser".into(),
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    }));
    assert_eq!(now_post.outcome(), api::Outcome::Done, "{:?}", now_post.answer);
    let group = now_post.posted().group.clone();

    let out = agent.hook_output(&pre, &root);
    let text = injected_system_message(&out);
    assert!(text.contains("take the parser"), "{text}");
    agent.until_state(Working);

    // Second PreInvocation sees nothing unread: `--now` was counted read.
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));

    // A `--when-idle` post while working stays unread across PreInvocation.
    let idle_post = client.ask(post(api::NewPost {
        operation: "idle-1".into(),
        group: group.clone(),
        to: vec!["p1".into()],
        body: "save until idle".into(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    }));
    assert_eq!(idle_post.outcome(), api::Outcome::Done, "{:?}", idle_post.answer);
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));

    // The daemon now knows this pane is hooked (`receives_at_work`), so a `--now` post while
    // working does not ring the doorbell and is delivered at the next PreInvocation.
    assert!(!agent.work.join("wakes").exists());
    let second_now = client.ask(post(api::NewPost {
        operation: "now-2".into(),
        group: group.clone(),
        to: vec!["p1".into()],
        body: "and the lexer".into(),
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    }));
    assert_eq!(second_now.outcome(), api::Outcome::Done, "{:?}", second_now.answer);
    let who = expect(
        &mut agent.control,
        msg(
            &msg_request::Caller { pane: Some("p1".into()), ..Default::default() },
            Asked::Who(msg_request::Who { group: Some(group.clone()) }),
        ),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Members(members)),
        ..
    })) = who.answer.detail
    else {
        panic!("expected members, got {:?}", who.answer);
    };
    let me = members.members.iter().find(|m| m.name == "p1").expect("p1 in group");
    assert_eq!(me.receives_at_work, Some(true), "expected hooked pane: {me:?}");
    assert!(!agent.work.join("wakes").exists(), "hooked pane must not receive typed wakes");

    let out2 = agent.hook_output(&pre, &root);
    assert!(injected_system_message(&out2).contains("and the lexer"), "{out2}");

    // Another `--when-idle` post after `--now` is read remains unread for p1.
    let final_idle = client.ask(post(api::NewPost {
        operation: "idle-2".into(),
        group: group.clone(),
        to: vec!["p1".into()],
        body: "after the turn".into(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    }));
    assert_eq!(final_idle.outcome(), api::Outcome::Done, "{:?}", final_idle.answer);
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));

    let read = expect(
        &mut agent.control,
        msg(
            &msg_request::Caller { pane: Some("p1".into()), ..Default::default() },
            Asked::Read(msg_request::Read { group: Some(group), ..Default::default() }),
        ),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Entries(entries)),
        ..
    })) = read.answer.detail
    else {
        panic!("expected entries, got {:?}", read.answer);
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
    assert_eq!(bodies, ["after the turn"]);
}

/// A compaction calls the model too, so its hooks run, and what they add to the conversation is
/// replaced by the summary a moment later.
#[test]
fn antigravity_compacting_leaves_its_messages_unread_and_is_woken_for_them_after() {
    let mut agent = AntigravityPane::start();
    let mut client = agent.daemon.api();
    let start = payload("start");
    let conversation = conversation(&start).to_string();
    agent.hook(&start, &conversation);
    agent.command("frame {number} working");
    agent.until_state(Working);
    agent.hook(&payload("pre-invocation"), &conversation);

    let posted = client.ask(post(api::NewPost {
        operation: "approved".into(),
        to: vec!["p1".into()],
        body: "the plan is approved".into(),
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    }));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);

    let compacting = recorded(COMPACT_REPORTS, "compact-pre-invocation");
    assert_eq!(agent.hook_output(&compacting, &conversation), serde_json::json!({}));
    assert!(!agent.work.join("wakes").exists(), "woken at work");

    std::fs::write(agent.work.join("first-full.jsonl"), checkpoint(10)).unwrap();
    agent.hook(&recorded(COMPACT_REPORTS, "compact-stop"), &conversation);
    agent.command("frame {number} idle");
    agent.until_state(Idle);
    let wake = until_some("a wake after the compaction", || {
        std::fs::read_to_string(agent.work.join("wakes")).ok().filter(|text| text.ends_with('\n'))
    });
    assert!(wake.contains(&posted.posted().group), "{wake}");

    let woken = agent.hook_output(&payload("pre-invocation"), &conversation);
    assert!(injected_system_message(&woken).contains("the plan is approved"), "{woken}");
}

#[test]
fn antigravity_subagent_pre_invocation_leaves_parents_now_messages_unread() {
    let mut agent = AntigravityPane::start();
    let mut client = agent.daemon.api();
    let mut start = payload("start");
    let root = conversation(&start).to_string();
    start["rootConversationId"] = root.clone().into();
    agent.hook(&start, &root);
    agent.command("frame {number} working");
    agent.until_state(Working);

    let mut parent_pre = payload("pre-invocation");
    parent_pre["rootConversationId"] = root.clone().into();
    assert_eq!(agent.hook_output(&parent_pre, &root), serde_json::json!({}));

    let posted = client.ask(post(api::NewPost {
        operation: "sub-now".into(),
        to: vec!["p1".into()],
        body: "parent eyes only".into(),
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    }));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);

    let subagent = "00000000-0000-4000-8000-000000000088";
    let mut sub_pre = payload("pre-invocation");
    sub_pre["conversationId"] = subagent.into();
    sub_pre["rootConversationId"] = root.clone().into();
    assert_eq!(agent.hook_output(&sub_pre, subagent), serde_json::json!({}));

    let out = agent.hook_output(&parent_pre, &root);
    assert!(injected_system_message(&out).contains("parent eyes only"), "{out}");
}

#[test]
fn antigravity_caps_long_hook_messages_below_its_step_limit_with_log_pointer() {
    let mut agent = AntigravityPane::start();
    let mut client = agent.daemon.api();
    let start = payload("start");
    let root = conversation(&start).to_string();
    agent.hook(&start, &root);
    agent.command("frame {number} working");
    agent.until_state(Working);
    let pre = payload("pre-invocation");
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));

    let long_body = format!("START_MARKER\n{}\nEND_MARKER", "a".repeat(52_000));
    let posted = client.ask(post(api::NewPost {
        operation: "long-now".into(),
        to: vec!["p1".into()],
        body: long_body,
        delivery: proto::Delivery::Now.into(),
        ..Default::default()
    }));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    let group = posted.posted().group.clone();
    let expected_since = posted.posted().number.saturating_sub(1);

    let out = agent.hook_output(&pre, &root);
    let text = injected_system_message(&out);
    assert!(text.len() <= 40_000, "exceeded 40_000 bytes: {}", text.len());
    assert!(text.contains("START_MARKER"), "missing start marker");
    assert!(!text.contains("END_MARKER"), "expected tail to be truncated");
    let expected_cmd = format!("zeno msg log --group {group} --since {expected_since}");
    assert!(
        text.contains(&expected_cmd),
        "missing log pointer {expected_cmd} in tail:\n{}",
        &text[text.len().saturating_sub(300)..]
    );
}

#[test]
fn antigravity_delivers_stdout_printed_before_report_times_out() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let root = conversation(&start).to_string();
    agent.hook(&start, &root);

    std::fs::write(
        agent.work.join("print-then-hold"),
        "--- crew #1 | lead ---\nprinted before timeout\n--- end crew #1 | lead ---\n",
    )
    .unwrap();
    let out = agent.hook_output(&payload("pre-invocation"), &root);
    assert!(agent.work.join("printed-then-held").exists());
    assert!(injected_system_message(&out).contains("printed before timeout"), "{out}");
}

#[test]
fn antigravity_falls_back_when_older_binary_rejects_read_messages_and_on_protocol_1_18() {
    let mut agent = AntigravityPane::start();
    let start = payload("start");
    let root = conversation(&start).to_string();

    // Older `zeno-daemon` binary rejects `--read-messages` with exit 2: report.py retries once
    // without `--read-messages`, so PreInvocation still lands state, session, and transcript.
    std::fs::write(agent.work.join("reject-read-messages"), "1\n").unwrap();
    let pre = payload("pre-invocation");
    assert_eq!(agent.hook_output(&pre, &root), serde_json::json!({}));
    agent.until_state(Working);
    assert_eq!(agent.pane().session.as_deref(), Some(root.as_str()));
    assert_eq!(agent.transcript().unwrap().session_id, root);
    let last = written(&agent.work.join("last-report"));
    assert!(!last.contains("--read-messages"), "retry should omit --read-messages: {last}");
    std::fs::remove_file(agent.work.join("reject-read-messages")).unwrap();

    // Older daemon speaking protocol 1.18: report lands, read is skipped, hook emits `{}`.
    let socket = agent.daemon.root().join("old-pre.sock");
    std::fs::write(agent.work.join("old-socket"), socket.display().to_string()).unwrap();
    let receiver = legacy_report(&socket);
    assert_eq!(agent.hook_output_as("old-hook", &pre, &root), serde_json::json!({}));
    let report = receiver.join().unwrap();
    assert_eq!(report.state(), Working);
    assert_eq!(report.session.as_deref(), Some(root.as_str()));
}
