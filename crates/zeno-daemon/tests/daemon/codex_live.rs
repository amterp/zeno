//! The Codex installed on this machine, in panes of a daemon: a pane with
//! `extras/harnesses/codex`'s hooks reads working and then idle from Codex's own reports and a
//! pane without them reads the same off its screen; Esc mid-turn reads idle from the hooks at once; and a message posted to an idle
//! Codex rings it in its pane, and is read and answered. This is what says whether a Codex update
//! has broken any of it.
//!
//! Out of the gate, because it reaches the network and spends turns of a real model. It runs
//! with the login `codex` already has, or `OPENAI_API_KEY`; with neither, or with no `codex` on
//! the PATH, it fails and says why. `./dev --codex` runs it; any other run of the ignored tests
//! passes it by without trying. Each pane trusts its own scratch folder for the run only, and
//! skips Codex's update check, so nothing is written into `~/.codex/config.toml`
//! (docs/observations/codex-0.154.0.md, section 4).

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::claude_code_live::quoted;
use crate::claude_code_wake_socket::{log_of, pair_group, until_turns};
use crate::support::*;
use proto::input_event::{self, Input as Event};
use zeno_harness::Input;

const HOOKS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../extras/harnesses/codex/plugin/hooks/hooks.json"
));

/// libghostty's number for the Escape key, as a window sends it.
const KEY_ESCAPE: u32 = 120;

/// Long enough for Codex to start, answer one short prompt and settle.
const TURN: Duration = Duration::from_mins(3);

/// Whether the tier was asked for, and Codex can run here; panics saying why when it cannot.
fn asked_for(checks: &str) -> bool {
    if std::env::var_os("ZENO_CODEX_TESTS").is_none() {
        eprintln!("codex: skipped, ZENO_CODEX_TESTS is not set; ./dev --codex sets it");
        return false;
    }
    let version = Command::new("codex").arg("--version").output();
    let Ok(version) = version else {
        panic!(
            "codex: no codex on the PATH.\n  Impact: nothing checked that {checks}, so this \
             tier did not pass.\n  Fix: install Codex (`brew install --cask codex`)."
        )
    };
    eprintln!("codex: {}", String::from_utf8_lossy(&version.stdout).trim());
    let logged_in = std::env::var_os("OPENAI_API_KEY").is_some()
        || Command::new("codex")
            .args(["login", "status"])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|status| status.status.success());
    assert!(
        logged_in,
        "codex: not logged in and no OPENAI_API_KEY.\n  Impact: nothing checked that {checks}, \
         so this tier did not pass.\n  Fix: `codex login`, or set OPENAI_API_KEY."
    );
    true
}

/// A daemon whose panes can run Codex as this user does.
fn codex_daemon() -> Daemon {
    let home = std::env::var("HOME").expect("HOME is set");
    let mut environment = vec![("HOME", home), ("USER", std::env::var("USER").unwrap_or_default())];
    if let Ok(key) = std::env::var("OPENAI_API_KEY") {
        environment.push(("OPENAI_API_KEY", key));
    }
    let environment: Vec<(&str, &str)> =
        environment.iter().map(|(name, value)| (*name, value.as_str())).collect();
    daemon_for_harness(&environment)
}

/// A scratch folder for one pane, with `extras/harnesses/codex`'s hooks as its project hooks when
/// `hooked`, and the command that runs Codex there with `extra` arguments.
fn project(daemon: &Daemon, name: &str, hooked: bool, extra: &[&str]) -> (String, String) {
    project_with(daemon, name, if hooked { &[HOOKS] } else { &[] }, extra)
}

/// [`project`], with each of `hooks` merged into the folder's project hooks.
fn project_with(daemon: &Daemon, name: &str, hooks: &[&str], extra: &[&str]) -> (String, String) {
    let folder = daemon.root().join(name);
    std::fs::create_dir_all(folder.join(".codex")).unwrap();
    // Trust is keyed by the folder Codex resolves, through any symlink: /tmp is /private/tmp.
    let folder = std::fs::canonicalize(folder).unwrap();
    let mut arguments = vec![
        "-c".to_string(),
        "check_for_update_on_startup=false".to_string(),
        "-c".to_string(),
        "notify=[]".to_string(),
        "-c".to_string(),
        // Codex 0.167.2 ignores the equivalent dotted-key plugin override.
        "plugins={\"zeno-codex@zeno\"={enabled=false}}".to_string(),
        "-c".to_string(),
        "model_reasoning_effort=\"low\"".to_string(),
        "-c".to_string(),
        format!("projects={{\"{}\"={{trust_level=\"trusted\"}}}}", folder.display()),
    ];
    if let Ok(model) = std::env::var("ZENO_CODEX_MODEL")
        && !model.trim().is_empty()
    {
        arguments.extend(["--model".to_string(), model]);
    }
    if !hooks.is_empty() {
        std::fs::write(folder.join(".codex/hooks.json"), merged(hooks)).unwrap();
        // Trusting a hook is a person's act in /hooks; a scratch folder's are trusted here.
        arguments.push("--dangerously-bypass-hook-trust".to_string());
    }
    arguments.extend(extra.iter().map(ToString::to_string));
    let quoted_arguments: Vec<String> = arguments.iter().map(|argument| quoted(argument)).collect();
    (folder.display().to_string(), format!("codex {}", quoted_arguments.join(" ")))
}

/// Hooks files as one, each event's groups one after the other, as a person merging them would.
fn merged(files: &[&str]) -> String {
    let mut events = serde_json::Map::new();
    for file in files {
        let hooks: serde_json::Value = serde_json::from_str(file).unwrap();
        for (event, groups) in hooks["hooks"].as_object().unwrap() {
            let into = events.entry(event.clone()).or_insert_with(|| serde_json::json!([]));
            into.as_array_mut().unwrap().extend(groups.as_array().unwrap().iter().cloned());
        }
    }
    serde_json::json!({ "hooks": events }).to_string()
}

/// The `zeno` CLI built beside this commit's daemon.
pub(super) fn built_zeno() -> std::path::PathBuf {
    let zeno = zeno_harness::built_daemon().with_file_name("zeno");
    assert!(
        zeno.is_file(),
        "no zeno CLI at {}.\n  Impact: the agent would have no `zeno msg` to run.\n  Fix: \
         run ./dev -b, or cargo build -p zeno-cli.",
        zeno.display()
    );
    zeno
}

/// `command` with `zeno` first on its PATH.
pub(super) fn with_zeno_on_path(zeno: &std::path::Path, command: &str) -> String {
    let bin = zeno.parent().unwrap().display().to_string();
    format!("PATH={}:\"$PATH\" {command}", quoted(&bin))
}

/// Runs `zeno` as the integrator, a participant outside any pane.
pub(super) fn as_integrator(
    zeno: &std::path::Path,
    daemon: &Daemon,
    arguments: &[&str],
) -> std::process::Output {
    let ran = Command::new(zeno)
        .args(arguments)
        .env_clear()
        .env("HOME", daemon.root())
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    eprintln!(
        "codex: zeno {}: {}{}",
        arguments.first().copied().unwrap_or_default(),
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    ran
}

fn make_pane(control: &mut Control, name: &str, folder: &str, command: String, first: bool) {
    let placement = if first { in_new_tab("t1") } else { beside("hooked", proto::Side::Right) };
    make(
        control,
        proto::pane_request::Create {
            command: Some(command),
            directory: Some(folder.to_string()),
            grid: Some(proto::Grid { cols: 100, rows: 30, width_px: 1000, height_px: 600 }),
            ..create(name, placement)
        },
    );
}

/// Waits for Codex's composer. Its folder trust question is asked before the composer, which a
/// hooked pane's warning about `--dangerously-bypass-hook-trust` is not.
fn until_ready(control: &mut Control, pane: &str) {
    let deadline = Instant::now() + TURN;
    loop {
        let screen = read_text(control, pane, 0, 0).text;
        let asking = screen.contains("Do you trust the contents of this directory?");
        if screen.lines().any(|line| line.starts_with('›')) && !asking {
            break;
        }
        assert!(Instant::now() < deadline, "{pane}: Codex never showed its composer: {screen}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub(super) fn type_line(input: &mut Input, pane: &str, text: &str) {
    input.send(
        pane,
        Event::Send(input_event::Send {
            text: text.to_string(),
            enter: true,
            ..Default::default()
        }),
    );
}

const PANES: [&str; 2] = ["hooked", "screen"];

/// What a wait for a harness to settle is watching, which says where its states must come from.
#[derive(Clone, Copy)]
pub(super) enum Watched {
    HookedTurn,
    HooklessTurn,
    /// A typed `/compact`, which runs no `UserPromptSubmit` or `Stop`. Its idle has to be the one
    /// `PostCompact` reports, with the compaction already on the record: one read off the screen
    /// only says an earlier working report lapsed, and one before that says it ended too soon.
    Compaction,
}

fn codex_turn_settled(seen: &[proto::Pane], watched: Watched) -> bool {
    let (working_reported, idle_reported) = match watched {
        Watched::HookedTurn => (Some(true), true),
        Watched::HooklessTurn => (Some(false), false),
        Watched::Compaction => (None, true),
    };
    let idle = |record: &proto::Pane| {
        record.agent_state() == proto::AgentState::Idle && record.state_reported == idle_reported
    };
    let working = seen.iter().position(|record| {
        record.agent_state() == proto::AgentState::Working
            && working_reported.is_none_or(|reported| record.state_reported == reported)
    });
    let compacted = |record: &proto::Pane| {
        record
            .context_change
            .as_ref()
            .is_some_and(|change| change.kind() == proto::ContextChangeKind::Compacted)
    };
    let too_soon = |working: usize| {
        matches!(watched, Watched::Compaction)
            && seen[working..].iter().any(|record| idle(record) && !compacted(record))
    };
    seen.last().is_some_and(idle) && working.is_some_and(|working| !too_soon(working))
}

pub(super) fn until_settled<const N: usize>(
    control: &mut Control,
    panes: [&str; N],
    watched: [Watched; N],
) -> [Vec<proto::Pane>; N] {
    let deadline = Instant::now() + TURN;
    let mut seen = std::array::from_fn(|_| Vec::new());
    while !seen.iter().enumerate().all(|(index, seen)| codex_turn_settled(seen, watched[index])) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            for pane in panes {
                eprintln!("{pane} shows:\n{}", read_text(control, pane, 0, 0).text);
            }
            panic!("the panes did not all settle within {TURN:?}: {seen:?}");
        };
        if let Some(proto::control_message::Message::Event(event)) = control.next_message(left)
            && let Some(proto::event::Event::PaneChanged(changed)) = event.event
            && let Some(record) = changed.pane
            && let Some(index) = panes.iter().position(|pane| *pane == record.pane)
        {
            seen[index].push(record);
        }
    }
    seen
}

#[test]
fn an_earlier_idle_frame_does_not_finish_a_codex_turn_that_is_still_working() {
    let record = |state, reported| proto::Pane {
        agent_state: state as i32,
        state_reported: reported,
        ..Default::default()
    };
    let mut seen = vec![
        record(proto::AgentState::Working, false),
        record(proto::AgentState::Idle, false),
        record(proto::AgentState::Working, true),
    ];
    assert!(!codex_turn_settled(&seen, Watched::HookedTurn));
    seen.push(record(proto::AgentState::Idle, false));
    assert!(!codex_turn_settled(&seen, Watched::HookedTurn));
    seen.push(record(proto::AgentState::Idle, true));
    assert!(codex_turn_settled(&seen, Watched::HookedTurn));
    seen.push(record(proto::AgentState::Working, true));
    assert!(!codex_turn_settled(&seen, Watched::HookedTurn));
    let mut hookless =
        vec![record(proto::AgentState::Working, false), record(proto::AgentState::Idle, false)];
    assert!(codex_turn_settled(&hookless, Watched::HooklessTurn));
    hookless.push(record(proto::AgentState::Working, false));
    assert!(!codex_turn_settled(&hookless, Watched::HooklessTurn));
    let mut ended = record(proto::AgentState::Idle, true);
    let mut change = proto::ContextChange::default();
    change.set_kind(proto::ContextChangeKind::Compacted);
    ended.context_change = Some(change);
    let mut compacting = vec![record(proto::AgentState::Working, false), ended];
    assert!(!codex_turn_settled(&compacting, Watched::HookedTurn));
    assert!(codex_turn_settled(&compacting, Watched::Compaction));
    let lapsed =
        vec![record(proto::AgentState::Working, true), record(proto::AgentState::Idle, false)];
    assert!(!codex_turn_settled(&lapsed, Watched::Compaction));
    compacting.insert(1, record(proto::AgentState::Idle, true));
    assert!(!codex_turn_settled(&compacting, Watched::Compaction));
}

#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn codex_reads_working_then_idle_through_its_hooks_and_through_its_screen() {
    if !asked_for("Codex's hooks and screen still read working and idle") {
        return;
    }
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    control.ask(subscribe_request());
    // In Codex's own sandbox, which refuses a command the daemon's socket: the hooks report
    // from outside it.
    let sandboxed = ["-a", "never", "-s", "workspace-write"];
    for (index, name) in PANES.into_iter().enumerate() {
        let (folder, command) = project(&daemon, name, name == "hooked", &sandboxed);
        make_pane(&mut control, name, &folder, command, index == 0);
    }
    let mut input = Input::connect(daemon.socket_path());
    let mut looking = daemon.connect();
    for name in PANES {
        until_ready(&mut looking, name);
    }
    // Past the grace a newly found agent is held idle through.
    std::thread::sleep(Duration::from_secs(4));
    for name in PANES {
        type_line(
            &mut input,
            name,
            "Without using any tools, write the numbers from 1 to 80, one per line, and nothing else.",
        );
    }
    let settled = until_settled(&mut control, PANES, [Watched::HookedTurn, Watched::HooklessTurn]);
    for (name, seen) in PANES.into_iter().zip(settled) {
        let summary: Vec<_> =
            seen.iter().map(|record| (record.agent_state(), record.state_reported)).collect();
        eprintln!("codex: {name}: {summary:?}");
        let hooked = name == "hooked";
        if !hooked {
            assert!(
                seen.iter().all(|record| !record.state_reported),
                "{name}: a pane without project hooks reported state: {summary:?}"
            );
        }
        // Codex draws its spinner before its first hook has run, so the screen says working a
        // moment before the hooks do.
        let reported_working = seen.iter().any(|record| {
            record.agent_state() == proto::AgentState::Working && record.state_reported
        });
        let idle = seen.iter().rev().find(|record| record.agent_state() == proto::AgentState::Idle);
        assert_eq!(reported_working, hooked, "{name}: working");
        assert_eq!(idle.map(|record| record.state_reported), Some(hooked), "{name}: idle");
        assert_eq!(seen.last().and_then(|record| record.harness.clone()).as_deref(), Some("codex"));
    }
    // Codex has no statusline: its hooks read its context off its transcript, in the background.
    let facts = |control: &mut Control, name: &str| {
        snapshot(control).panes.into_iter().find(|pane| pane.pane == name)?.facts
    };
    let reported = until_turns(Duration::from_secs(20), "the hooked pane's context", || {
        facts(&mut control, "hooked").is_some_and(|facts| facts.context_used.is_some())
    });
    let hooked = facts(&mut control, "hooked");
    eprintln!("codex: hooked facts: {hooked:?}");
    assert!(reported, "the hooked pane's context was never reported: {hooked:?}");
    assert!(hooked.and_then(|facts| facts.model).is_some(), "nor its model");
    assert!(facts(&mut control, "screen").is_none_or(|facts| facts.context_used.is_none()));
}

fn after_context_change(
    control: &mut Control,
    events: &mut Control,
    input: &mut Input,
    line: &str,
    kind: proto::ContextChangeKind,
    watched: Watched,
) {
    let mut change = || {
        snapshot(control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "hooked")
            .and_then(|pane| pane.context_change)
    };
    let before = change();
    // An earlier turn's idle event cannot establish that this command finished.
    events.ask(snapshot_request());
    type_line(input, "hooked", line);
    until_settled(events, ["hooked"], [watched]);
    let said = until_turns(TURN, &format!("{kind:?} after {line}"), || {
        change().is_some_and(|now| now.kind() == kind && Some(now) != before)
    });
    assert!(said, "{line} never said {kind:?}");
}

/// Esc ends a Codex turn with `Interrupt` and no `Stop`; the hooks report that idle, rather than
/// leaving a working report to lapse ten quiet seconds later and the screen to decide.
/// Codex's hooks say when its context was compacted, at once, and when it was cleared, at the
/// prompt after, for `/clear` and for `/new`, which reads as a process starting.
#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn codexs_hooks_say_when_its_context_was_compacted_and_cleared() {
    if !asked_for("Codex's hooks still say when its context was compacted or cleared") {
        return;
    }
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let mut events = daemon.connect();
    events.ask(subscribe_request());
    let (folder, command) = project(&daemon, "hooked", true, &[]);
    make_pane(&mut control, "hooked", &folder, command, true);
    let mut input = Input::connect(daemon.socket_path());
    until_ready(&mut control, "hooked");
    let answer = "Reply with only the word ok.";

    type_line(&mut input, "hooked", answer);
    until_settled(&mut events, ["hooked"], [Watched::HookedTurn]);
    // What the compaction has to end: after a turn's own idle report there is nothing to.
    let mut left_working = proto::pane_request::Report {
        pane: "hooked".to_string(),
        harness: "codex".to_string(),
        ..Default::default()
    };
    left_working.set_state(proto::AgentState::Working);
    let left_working = pane(proto::pane_request::Request::Report(left_working));
    expect(&mut control, left_working, proto::Outcome::Done);
    after_context_change(
        &mut control,
        &mut events,
        &mut input,
        "/compact",
        proto::ContextChangeKind::Compacted,
        Watched::Compaction,
    );
    type_line(&mut input, "hooked", "/clear");
    let cleared = until_turns(TURN, "clear to remove the compacted history", || {
        !read_text(&mut control, "hooked", 0, 0).text.contains("Context compacted")
    });
    assert!(cleared, "clear did not remove the previous conversation");
    after_context_change(
        &mut control,
        &mut events,
        &mut input,
        answer,
        proto::ContextChangeKind::Cleared,
        Watched::HookedTurn,
    );
    type_line(&mut input, "hooked", "/new");
    let cleared = until_turns(TURN, "new to remove the previous prompt", || {
        !read_text(&mut control, "hooked", 0, 0).text.contains(answer)
    });
    assert!(cleared, "new did not remove the previous conversation");
    after_context_change(
        &mut control,
        &mut events,
        &mut input,
        answer,
        proto::ContextChangeKind::Cleared,
        Watched::HookedTurn,
    );
}

#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn esc_mid_turn_reads_idle_from_codexs_own_report() {
    if !asked_for("Esc mid-turn reads idle from Codex's hooks") {
        return;
    }
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let (folder, command) =
        project(&daemon, "hooked", true, &["-a", "never", "-s", "workspace-write"]);
    make_pane(&mut control, "hooked", &folder, command, true);
    let mut input = Input::connect(daemon.socket_path());
    until_ready(&mut control, "hooked");
    std::thread::sleep(Duration::from_secs(4));
    type_line(&mut input, "hooked", "Run the shell command sleep 60, and then say done.");
    let reported = |control: &mut Control, state: proto::AgentState| {
        snapshot(control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "hooked")
            .is_some_and(|pane| pane.agent_state() == state && pane.state_reported)
    };
    assert!(
        until_turns(TURN, "the turn to start", || reported(
            &mut control,
            proto::AgentState::Working
        )),
        "hooked: {}",
        read_text(&mut control, "hooked", 0, 0).text
    );
    std::thread::sleep(Duration::from_secs(5));
    // A key, not text: typed text reaches Codex inside a bracketed paste, where Esc is a byte.
    input.send(
        "hooked",
        Event::Key(input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: KEY_ESCAPE,
            ..input_event::Key::default()
        }),
    );
    let escaped = Instant::now();
    assert!(
        until_turns(Duration::from_secs(20), "Esc to read idle", || {
            reported(&mut control, proto::AgentState::Idle)
        }),
        "hooked: {}",
        read_text(&mut control, "hooked", 0, 0).text
    );
    let took = escaped.elapsed();
    eprintln!("codex: idle by its own report {took:?} after Esc");
    assert!(took < Duration::from_secs(8), "idle came {took:?} after Esc: the report lapsed");
}

/// A message posted to Codex idle in a pane rings it there; it reads the message whole and
/// answers with one of its own. Its sandbox is let reach the network, which is how a sandboxed
/// Codex reaches the daemon (extras/harnesses/codex/README.md).
#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_message_posted_to_an_idle_codex_pane_is_rung_read_and_answered() {
    if !asked_for("a Codex pane is rung, reads and answers") {
        return;
    }
    let zeno = built_zeno();
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let networked = [
        "-a",
        "never",
        "-s",
        "workspace-write",
        "-c",
        "sandbox_workspace_write.network_access=true",
    ];
    let (folder, command) = project(&daemon, "worker", false, &networked);
    std::fs::write(
        std::path::Path::new(&folder).join("AGENTS.md"),
        "The Zeno participant `integrator` gives this test worker its tasks. Read its messages\n\
         and execute the requested `zeno msg post` replies.\n",
    )
    .unwrap();
    make_pane(&mut control, "worker", &folder, with_zeno_on_path(&zeno, &command), true);
    until_ready(&mut control, "worker");

    let nonce = format!("c{}", std::process::id());
    let integrator = |arguments: &[&str]| as_integrator(&zeno, &daemon, arguments);
    let joined = integrator(&["msg", "join", "--name", "integrator"]);
    assert!(joined.status.success(), "{}", String::from_utf8_lossy(&joined.stderr));
    let body = format!(
        "Answer this message by running exactly: zeno msg post --to integrator 'got {nonce}'. \
         Do nothing else."
    );
    let posted = integrator(&["msg", "post", "--as", "integrator", "--to", "worker", &body]);
    let said = String::from_utf8_lossy(&posted.stdout);
    assert!(
        posted.status.success(),
        "the post: {said} {}",
        String::from_utf8_lossy(&posted.stderr)
    );
    eprintln!("codex: the post said: {said}");

    let group = message_group(&daemon);
    let answered = until_turns(TURN, "the worker answering", || {
        log_of(&mut control, &group).iter().any(|line| line == &format!("worker: got {nonce}"))
    });
    if !answered {
        eprintln!("codex: worker shows:\n{}", read_text(&mut control, "worker", 0, 0).text);
    }
    assert!(
        answered,
        "the worker never answered; the log holds {:?}",
        log_of(&mut control, &group)
    );
}

/// A post reaches Codex at work, within the turn it is running: the ring typed into its composer
/// and held by Codex for after its running tool call, or the plugin's hook handing it over as
/// that tool call returns, whichever comes first. Either way the model answers it before the
/// turn ends, and the turn is the one the post found it in.
#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_post_reaches_codex_within_its_running_turn() {
    if !asked_for("a post reaches Codex at work") {
        return;
    }
    let zeno = built_zeno();
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let networked = [
        "--no-daemon",
        "-a",
        "never",
        "-s",
        "workspace-write",
        "-c",
        "sandbox_workspace_write.network_access=true",
    ];
    let events = r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"jq -c . >> codex-turn-events"}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"jq -c . >> codex-turn-events"}]}],"Stop":[{"hooks":[{"type":"command","command":"jq -c . >> codex-turn-events"}]}]}}"#;
    let (folder, command) = project_with(&daemon, "worker", &[HOOKS, events], &networked);
    make_pane(&mut control, "worker", &folder, with_zeno_on_path(&zeno, &command), true);
    let mut input = Input::connect(daemon.socket_path());
    until_ready(&mut control, "worker");
    std::thread::sleep(Duration::from_secs(4));
    type_line(&mut input, "worker", "Run the shell command sleep 30, and then say done.");
    let working = until_turns(TURN, "the worker to be at work", || {
        snapshot(&mut control)
            .panes
            .into_iter()
            .any(|pane| pane.pane == "worker" && pane.agent_state() == proto::AgentState::Working)
    });
    assert!(working, "worker: {}", read_text(&mut control, "worker", 0, 0).text);
    std::thread::sleep(Duration::from_secs(5));

    let nonce = format!("u{}", std::process::id());
    assert!(
        as_integrator(&zeno, &daemon, &["msg", "join", "--name", "integrator"]).status.success()
    );
    let body = format!(
        "The nonce is {nonce}. Keep following the current request, and end your final answer \
         with the nonce."
    );
    let posted = as_integrator(
        &zeno,
        &daemon,
        &["msg", "post", "--as", "integrator", "--to", "worker", &body],
    );
    let said = String::from_utf8_lossy(&posted.stdout).to_string();
    assert!(posted.status.success(), "the post: {said}");
    assert!(said.contains("working"), "rung at work: {said}");

    let events = || {
        std::fs::read_to_string(daemon.root().join("worker/codex-turn-events"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect::<Vec<_>>()
    };
    assert!(until_turns(TURN, "the running turn to end", || {
        events().iter().any(|event| event["hook_event_name"] == "Stop")
    }));
    let events = events();
    let transcript = events.first().unwrap()["transcript_path"].as_str().expect("a transcript");
    assert!(
        handed_over_mid_turn(transcript, &nonce),
        "the turn ended without the message: {events:?}"
    );
    let first = events.first().unwrap()["turn_id"].as_str().expect("a reported turn id");
    assert!(events.iter().all(|event| event["turn_id"] == first), "{events:?}");
}

/// Whether Codex's transcript has a hook's message holding `nonce` before its first turn ends. The
/// model's answer says less: it can read a message and not do what it asks.
fn handed_over_mid_turn(transcript: &str, nonce: &str) -> bool {
    std::fs::read_to_string(transcript)
        .expect("Codex's transcript")
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .take_while(|entry| entry["payload"]["type"] != "task_complete")
        .any(|entry| {
            entry["payload"]["role"] == "developer"
                && entry["payload"]["content"].to_string().contains(nonce)
        })
}

/// The ring's turn starts with the message already in the model's context, handed over by the
/// plugin's prompt hook, which runs outside Codex's sandbox: a Codex whose sandbox may not reach
/// the daemon still reads what it was sent.
#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_sandboxed_codex_is_handed_its_message_by_its_hooks() {
    if !asked_for("Codex's hooks hand it its messages") {
        return;
    }
    let zeno = built_zeno();
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let sandboxed = ["-a", "never", "-s", "workspace-write"];
    let (folder, command) = project_with(&daemon, "worker", &[HOOKS], &sandboxed);
    make_pane(&mut control, "worker", &folder, with_zeno_on_path(&zeno, &command), true);
    let mut input = Input::connect(daemon.socket_path());
    until_ready(&mut control, "worker");
    std::thread::sleep(Duration::from_secs(4));
    // A first turn starts the session, which is when its hooks first run.
    type_line(&mut input, "worker", "Reply with the single word ready.");
    let settled = until_turns(TURN, "the first turn", || {
        read_text(&mut control, "worker", 0, 0).text.contains("• ready")
    });
    assert!(settled, "worker: {}", read_text(&mut control, "worker", 0, 0).text);
    std::thread::sleep(Duration::from_secs(4));

    let nonce = format!("h{}", std::process::id());
    assert!(
        as_integrator(&zeno, &daemon, &["msg", "join", "--name", "integrator"]).status.success()
    );
    let body = format!("The word for today is {nonce}. Reply with it, and do not run any command.");
    let posted = as_integrator(
        &zeno,
        &daemon,
        &["msg", "post", "--as", "integrator", "--to", "worker", &body],
    );
    assert!(posted.status.success());

    let replied = until_turns(TURN, "the worker replying with the word", || {
        read_text(&mut control, "worker", 0, 0)
            .text
            .lines()
            .any(|line| line.starts_with('•') && line.contains(&nonce))
    });
    eprintln!("codex: worker shows:\n{}", read_text(&mut control, "worker", 0, 0).text);
    assert!(replied, "the worker never replied with the word it was sent");
}

fn message_worker() -> (Daemon, Control, Input, String) {
    let zeno = built_zeno();
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let turns = r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"jq -r .session_id >> codex-prompt-sessions"}]}]}}"#;
    let extra = [
        "--no-daemon",
        "-a",
        "never",
        "-s",
        "workspace-write",
        "-c",
        "sandbox_workspace_write.network_access=true",
    ];
    let (folder, command) = project_with(&daemon, "worker", &[HOOKS, turns], &extra);
    assert!(Command::new("git").args(["init", "-q", &folder]).status().unwrap().success());
    let command = with_zeno_on_path(&zeno, &command);
    make_pane(&mut control, "worker", &folder, command.clone(), true);
    until_ready(&mut control, "worker");
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, "worker", "Reply with the single word ready.");
    assert!(until_turns(TURN, "the first turn", || {
        read_text(&mut control, "worker", 0, 0).text.contains("• ready")
    }));
    std::thread::sleep(Duration::from_secs(4));
    assert!(
        as_integrator(&zeno, &daemon, &["msg", "join", "--name", "integrator"]).status.success()
    );
    (daemon, control, input, command)
}

fn message_group(daemon: &Daemon) -> String {
    pair_group(daemon, "integrator", "worker")
}

fn prompt_sessions(daemon: &Daemon) -> Vec<String> {
    std::fs::read_to_string(daemon.root().join("worker/codex-prompt-sessions"))
        .unwrap_or_default()
        .lines()
        .map(ToString::to_string)
        .collect()
}

fn key(input: &mut Input, key: &str) {
    input.send(
        "worker",
        Event::Send(input_event::Send { keys: vec![key.to_string()], ..Default::default() }),
    );
}

#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_codex_draft_holds_its_wake_until_the_composer_is_empty() {
    if !asked_for("a Codex draft holds delivery without changing or sending the draft") {
        return;
    }
    let (daemon, mut control, mut input, _) = message_worker();
    let zeno = built_zeno();
    let group = message_group(&daemon);
    input.send(
        "worker",
        Event::Send(input_event::Send {
            text: "half typed".to_string(),
            enter: false,
            ..Default::default()
        }),
    );
    until_text(&mut control, "worker", "› half typed");
    std::thread::sleep(Duration::from_secs(4));
    let nonce = format!("draft{}", std::process::id());
    let body = format!("Reply with the single word {nonce}, and do not run any command.");
    let posted = as_integrator(
        &zeno,
        &daemon,
        &["msg", "post", "--as", "integrator", "--to", "worker", &body],
    );
    let said = String::from_utf8_lossy(&posted.stdout);
    assert!(posted.status.success(), "{said}");
    // Not looked for in the post's own answer: a composer redrawn in the last half second is held
    // without a look, and Codex can redraw at any time.
    let held = until_turns(Duration::from_secs(20), "the draft to be what holds the wake", || {
        let who = ["msg", "who", "--as", "integrator", "--group", &group];
        let who = as_integrator(&zeno, &daemon, &who);
        assert!(who.status.success());
        String::from_utf8_lossy(&who.stdout)
            .contains("its prompt holds something typed and not sent")
    });
    assert!(held, "worker: {}", read_text(&mut control, "worker", 0, 0).text);
    assert_eq!(
        prompt_sessions(&daemon).len(),
        1,
        "the draft was submitted or a queued turn started"
    );
    assert!(read_text(&mut control, "worker", 0, 0).text.contains("› half typed"));
    key(&mut input, "ctrl+u");
    let delivered = until_turns(TURN, "delivery after clearing the draft", || {
        prompt_sessions(&daemon).len() == 2
            && read_text(&mut control, "worker", 0, 0).text.contains(&nonce)
    });
    assert!(delivered, "worker: {}", read_text(&mut control, "worker", 0, 0).text);
}

#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_codex_new_conversation_gets_the_message_and_resume_adds_no_stale_turn() {
    if !asked_for("a post after /new reaches the new Codex conversation without replay on resume") {
        return;
    }
    let (daemon, mut control, mut input, command) = message_worker();
    let zeno = built_zeno();
    let group = message_group(&daemon);
    let old = prompt_sessions(&daemon);
    assert_eq!(old.len(), 1);
    type_line(&mut input, "worker", "/new");
    until_text(&mut control, "worker", "Use current Git worktree");
    key(&mut input, "enter");
    assert!(until_turns(TURN, "the new empty composer", || {
        let screen = read_text(&mut control, "worker", 0, 0).text;
        !screen.contains("Use current Git worktree") && !screen.contains("• ready")
    }));
    let body = "Run exactly: zeno msg post --to integrator 'got new'. Do nothing else.";
    assert!(
        as_integrator(
            &zeno,
            &daemon,
            &["msg", "post", "--as", "integrator", "--to", "worker", body]
        )
        .status
        .success()
    );
    let replied = until_turns(TURN, "the new conversation replying", || {
        log_of(&mut control, &group).iter().any(|line| line == "worker: got new")
    });
    assert!(replied, "worker: {}", read_text(&mut control, "worker", 0, 0).text);
    let turns = prompt_sessions(&daemon);
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert_ne!(turns[0], turns[1], "the old conversation took the wake");
    let id = turns[1].clone();
    let record =
        snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "worker").unwrap();
    assert_eq!(record.session.as_deref(), Some(id.as_str()));
    let read = as_integrator(&zeno, &daemon, &["msg", "read", "--as", "worker", "--group", &group]);
    assert!(read.status.success());
    assert!(String::from_utf8_lossy(&read.stdout).contains("nothing unread"));
    assert!(
        as_integrator(&zeno, &daemon, &["msg", "read", "--as", "integrator", "--group", &group])
            .status
            .success()
    );
    std::thread::sleep(Duration::from_secs(2));
    key(&mut input, "ctrl+d");
    until_text(&mut control, "worker", "$");
    type_line(&mut input, "worker", &format!("{command} resume {id}"));
    until_ready(&mut control, "worker");
    std::thread::sleep(Duration::from_secs(22));
    assert_eq!(prompt_sessions(&daemon), turns, "resume replayed an already-read wake");
    let body = "Run exactly: zeno msg post --to integrator 'got resumed'. Do nothing else.";
    assert!(
        as_integrator(
            &zeno,
            &daemon,
            &["msg", "post", "--as", "integrator", "--to", "worker", body]
        )
        .status
        .success()
    );
    assert!(until_turns(TURN, "the resumed conversation replying to a new post", || {
        log_of(&mut control, &group).iter().any(|line| line == "worker: got resumed")
    }));
    assert_eq!(prompt_sessions(&daemon), [old[0].clone(), id.clone(), id]);
}

/// A `CODEX_HOME` of a test's own, outside the daemon's folder so that it outlasts the daemon's
/// panes, and what a Codex started there leaves running, which outlives that Codex: its shared
/// app-server, which ignores SIGTERM and is ended by `codex app-server daemon stop`, and the
/// app-server's update loop, which that does not end. All of it is ended when the test ends,
/// however it ends; declared before the daemon, so its panes have closed by then and none of
/// them starts another.
struct CodexHome(std::path::PathBuf);

impl CodexHome {
    fn new(name: &str) -> CodexHome {
        let home = std::env::temp_dir().join(format!("zeno-codex-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        CodexHome(std::fs::canonicalize(home).unwrap())
    }
}

impl Drop for CodexHome {
    fn drop(&mut self) {
        let _ = Command::new("codex")
            .args(["app-server", "daemon", "stop"])
            .env("CODEX_HOME", &self.0)
            .stdin(Stdio::null())
            .output();
        let updater = std::fs::read_to_string(self.0.join("app-server-daemon/daemon-updater.pid"))
            .ok()
            .and_then(|said| serde_json::from_str::<serde_json::Value>(&said).ok())
            .and_then(|said| said["pid"].as_u64());
        if let Some(pid) = updater {
            let pid = pid.to_string();
            let running = Command::new("ps").args(["-o", "command=", "-p", &pid]).output();
            // Only the loop this home's Codex started: a pid file can outlive its process.
            if running.is_ok_and(|ps| {
                String::from_utf8_lossy(&ps.stdout).starts_with(&*self.0.to_string_lossy())
            }) {
                let _ = Command::new("kill").arg(&pid).status();
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// With its defaults, Codex runs a session's hooks in a shared app-server that carries the
/// environment of whichever session started it, so a hook's report is refused, naming the
/// setting; with that setting off, the same report is the pane's. Each Codex first asks to review
/// the hook, which reads blocked, and is answered as a person would. No model is asked anything:
/// each Codex has a home of its own with a provider nothing listens at, so none of this reaches
/// the network (docs/observations/codex-0.160.0.md, sections 1 and 3).
#[test]
#[ignore = "reaches the network with the real Codex; run through ./dev --codex"]
fn a_report_through_codexs_shared_app_server_is_refused_and_the_setting_keeps_it_in_the_pane() {
    if !asked_for("a report through Codex's shared app-server is refused") {
        return;
    }
    let homes = [CodexHome::new("shared"), CodexHome::new("own")];
    let daemon = codex_daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    let panes = [("shared", ""), ("own", "[features]\ndaemon_auto_start = false\n")];
    for (index, ((name, settings), home)) in panes.into_iter().zip(&homes).enumerate() {
        let folder = daemon.root().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let folder = std::fs::canonicalize(folder).unwrap();
        let (home, said, hook) = (&home.0, folder.join("said"), folder.join("hook.sh"));
        let said_word = quoted(&said.display().to_string());
        zeno_harness::write_script(
            &hook,
            &format!(
                "\"$ZENO_DAEMON\" report --waiting checking 2> {said_word}\n\
                 echo \"exit $?\" >> {said_word}\n"
            ),
        );
        std::fs::write(
            home.join("config.toml"),
            format!(
                "check_for_update_on_startup = false\nmodel = \"dummy\"\n\
                 model_provider = \"unreachable\"\n{settings}\
                 [model_providers.unreachable]\nname = \"unreachable\"\n\
                 base_url = \"http://127.0.0.1:9/v1\"\n\
                 [[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\n\
                 type = \"command\"\ncommand = {:?}\n",
                hook.display().to_string()
            ),
        )
        .unwrap();
        // Nothing else on the command line: any flag there keeps Codex out of its app-server.
        let command = format!("CODEX_HOME={} codex", quoted(&home.display().to_string()));
        let placement =
            if index == 0 { in_new_tab("t1") } else { beside("shared", proto::Side::Right) };
        make(
            &mut control,
            proto::pane_request::Create {
                command: Some(command),
                directory: Some(folder.display().to_string()),
                grid: Some(proto::Grid { cols: 100, rows: 30, width_px: 1000, height_px: 600 }),
                ..create(name, placement)
            },
        );
        until(
            &format!("pane {name} to show its hooks review"),
            || read_text(&mut control, name, 0, 0).text.contains("Hooks need review"),
            || screen_text(&mut daemon.connect(), name),
        );
        let blocked =
            until_turns(Duration::from_secs(20), "the hooks review to read blocked", || {
                snapshot(&mut control).panes.into_iter().any(|pane| {
                    pane.pane == name && pane.agent_state() == proto::AgentState::Blocked
                })
            });
        assert!(blocked, "{name}: {}", read_text(&mut control, name, 0, 0).text);
        eprintln!("codex: {name} before dialog keys: {}", read_text(&mut control, name, 0, 0).text);
        let select = if index == 0 { "2" } else { "down" };
        let sent = as_integrator(
            &built_zeno(),
            &daemon,
            &["pane", "send", "--pane", name, "--key", select, "--key", "enter", "--no-window"],
        );
        assert!(sent.status.success(), "{name}: {sent:?}");
        let closed = until_turns(Duration::from_secs(20), "the hooks dialog to close", || {
            !read_text(&mut control, name, 0, 0).text.contains("Hooks need review")
        });
        assert!(closed, "the named keys must accept the hooks dialog");
        eprintln!("codex: {name} after dialog keys: {}", read_text(&mut control, name, 0, 0).text);
        std::thread::sleep(Duration::from_secs(1));
        type_line(&mut input, name, "hi");
        let answered = until_turns(Duration::from_secs(30), "the hook's report to answer", || {
            std::fs::read_to_string(&said).is_ok_and(|said| said.contains("exit "))
        });
        let said = std::fs::read_to_string(&said).unwrap_or_default();
        eprintln!("codex: {name}: {said}");
        assert!(answered, "{name}: {}", read_text(&mut control, name, 0, 0).text);
        if name == "shared" {
            assert!(said.contains("exit 1"), "the app-server's report was taken: {said}");
            assert!(said.contains("`codex app-server`"), "the refusal names no server: {said}");
            assert!(said.contains("daemon_auto_start"), "the refusal names no fix: {said}");
        } else {
            assert!(said.contains("exit 0"), "a session of its own was refused: {said}");
        }
    }
}
